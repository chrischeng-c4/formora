"""0.6: game runtime, AI, audio, UI, saves, and multiplayer acceptance case. See Epic #7."""

from __future__ import annotations

import json
import math
import struct
import sys
import zlib
from pathlib import Path

AUDIO_DURATION_EXPECTED_S = 60.0
AUDIO_DURATION_TOLERANCE_S = 0.02
AUDIO_PEAK_MIN_DBFS = -40.0
HUD_WIDTH = 1280
HUD_HEIGHT = 720
MAX_PLAY_TICKS = 3600
SAVE_AT_TICK = 300
SEED = 7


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
    """Decode a non-interlaced PNG into (width, height, bit_depth, color_type, raw_pixels) using stdlib only."""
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


def _find_node(nodes: list[dict], node_id: str) -> dict:
    for node in nodes:
        if node.get("id") == node_id:
            return node
    raise AssertionError(f"UI node {node_id!r} not found in {[n.get('id') for n in nodes]}")


def _udp_driver_script() -> str:
    """Self-contained stdlib script driving real 3-process loopback UDP serve + 2 joins (Epic #7 Step 9)."""
    return r'''
import json
import subprocess
import sys
import time
from pathlib import Path


def wait_for_ready_addr(ready_path: Path, timeout_s: float = 10.0) -> str:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if ready_path.is_file():
            raw = ready_path.read_text(encoding="utf-8").strip()
            if raw:
                doc = json.loads(raw)
                addr = doc.get("addr") or doc.get("bind")
                if addr:
                    return str(addr)
        time.sleep(0.02)
    raise AssertionError(f"timed out waiting for ready file {ready_path}")


def main() -> None:
    binary, project, work_dir = sys.argv[1:4]
    ready_path = Path(work_dir) / "net_ready.json"
    if ready_path.exists():
        ready_path.unlink()

    srv = subprocess.Popen(
        [
            binary,
            "net",
            "serve",
            "--project",
            project,
            "--bind",
            "127.0.0.1:0",
            "--ready-file",
            str(ready_path),
            "--ticks",
            "120",
            "--expect-clients",
            "2",
            "--seed",
            "7",
            "--timeout-ms",
            "10000",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )

    clients = []
    try:
        addr = wait_for_ready_addr(ready_path, timeout_s=10.0)
        for _ in range(2):
            c = subprocess.Popen(
                [
                    binary,
                    "net",
                    "join",
                    "--project",
                    project,
                    "--server",
                    addr,
                    "--timeout-ms",
                    "10000",
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
            )
            clients.append(c)

        c_outs = [c.communicate(timeout=30) for c in clients]
        s_out = srv.communicate(timeout=30)
    except Exception:
        for proc in [srv, *clients]:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
        raise

    assert srv.returncode == 0, f"net serve exited {srv.returncode}: stdout={s_out[0]} stderr={s_out[1]}"
    s_doc = json.loads(s_out[0])
    assert s_doc.get("ok") is True, f"net serve not ok: {s_doc}"
    s_hash = s_doc["result"]["state_sha256"]
    assert isinstance(s_hash, str) and len(s_hash) == 64, f"invalid server hash: {s_hash!r}"

    c_hashes = []
    for idx, (proc, (out, err)) in enumerate(zip(clients, c_outs)):
        assert proc.returncode == 0, f"net join[{idx}] exited {proc.returncode}: stdout={out} stderr={err}"
        c_doc = json.loads(out)
        assert c_doc.get("ok") is True, f"net join[{idx}] not ok: {c_doc}"
        ch = c_doc["result"]["state_sha256"]
        assert ch == s_hash, f"client[{idx}] hash {ch} != server hash {s_hash}"
        c_hashes.append(ch)

    print(
        json.dumps(
            {
                "ok": True,
                "addr": addr,
                "server_state_sha256": s_hash,
                "client_state_sha256": c_hashes,
            }
        )
    )


if __name__ == "__main__":
    main()
'''


def define(case):
    chain = case.chain("robot-course")
    project = str(chain.dir / "course.formora")
    replay_path = str(chain.dir / "run.replay.json")
    save_path = str(chain.dir / "slot1.fsave")
    mix_path = str(chain.dir / "mix.wav")
    hud_png = chain.dir / "hud.png"
    udp_driver = chain.dir / "udp_driver.py"
    udp_driver.write_text(_udp_driver_script(), encoding="utf-8")

    # Shared state captured across sequential steps in this chain.
    captured: dict[str, object] = {}

    def check_ok(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"

    def check_validate_clean(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        assert doc["result"]["passed"] is True, doc
        assert doc["result"]["total"] == 0, f"expected 0 problems, got {doc['result']['total']}"

    def check_nav_path(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        length = doc["result"]["length"]
        assert isinstance(length, (int, float)) and math.isfinite(length) and length > 0.0, doc
        waypoints = doc["result"].get("path") or doc["result"].get("waypoints") or []
        assert len(waypoints) >= 2, f"expected path with >=2 waypoints: {doc}"

    def check_autonomous_win(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        result = doc["result"]
        end_tick = result["completed_ticks"]
        assert isinstance(end_tick, int) and 0 < end_tick <= MAX_PLAY_TICKS, f"invalid end_tick: {result}"
        ended = result.get("ended") or {}
        assert ended.get("outcome") == "win", f"expected win outcome: {result}"
        final_hash = result["final_state_sha256"]
        assert isinstance(final_hash, str) and len(final_hash) == 64, f"invalid final hash: {result}"
        captured["end_tick"] = end_tick
        captured["final_state_sha256"] = final_hash
        assert Path(replay_path).is_file(), "replay file was not written"

    def check_end_state_won(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        assert doc["result"]["variables"]["won"] is True, f"expected won=true at end tick: {doc}"

    def check_replay_ok(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        assert doc["result"]["passed"] is True, f"replay verification failed: {doc}"

    def check_save_inspect(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        expected_tick = min(SAVE_AT_TICK, int(captured["end_tick"]))
        assert res["tick"] == expected_tick, f"expected save tick {expected_tick}: {doc}"
        assert res["save_schema_version"] == 1, doc
        assert res["has_ai"] is True, doc
        assert Path(save_path).is_file(), "save file was not written"

    def check_resumed_matches_straight(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        result = doc["result"]
        assert result["ended"]["outcome"] == "win", result
        assert result["completed_ticks"] == captured["end_tick"], (
            f"resumed ticks {result['completed_ticks']} != straight {captured['end_tick']}"
        )
        assert result["final_state_sha256"] == captured["final_state_sha256"], (
            f"resumed hash {result['final_state_sha256']} != straight {captured['final_state_sha256']}"
        )

    def check_audio_mix(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        dur = res["duration_seconds"]
        peak = res["peak_dbfs"]
        assert abs(dur - AUDIO_DURATION_EXPECTED_S) <= AUDIO_DURATION_TOLERANCE_S, (
            f"expected duration {AUDIO_DURATION_EXPECTED_S} +/- {AUDIO_DURATION_TOLERANCE_S} s, got {dur}"
        )
        assert peak > AUDIO_PEAK_MIN_DBFS, f"expected peak > {AUDIO_PEAK_MIN_DBFS} dBFS, got {peak}"
        assert Path(mix_path).is_file(), "mix.wav was not written"

    def check_ui_layout_win(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        nodes = doc["result"]["nodes"]
        status_node = _find_node(nodes, "hud_status")
        text = status_node.get("text", "")
        assert "WIN" in text, f"expected win text in hud_status at winning tick, got {text!r}"

    def check_ui_render_png(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        assert doc["result"]["width"] == HUD_WIDTH and doc["result"]["height"] == HUD_HEIGHT, doc
        assert hud_png.is_file(), "hud.png was not written"
        width, height, bit_depth, color_type, raw = _decode_png(hud_png.read_bytes())
        assert (width, height) == (HUD_WIDTH, HUD_HEIGHT), f"unexpected PNG dimensions {width}x{height}"
        assert bit_depth == 8 and color_type == 6, f"unexpected PNG format depth={bit_depth} type={color_type}"
        # Verify the HUD image is non-uniform (panel + rendered text pixels present).
        unique_pixels = set()
        for offset in range(0, len(raw), 4):
            unique_pixels.add(raw[offset : offset + 4])
            if len(unique_pixels) >= 3:
                break
        assert len(unique_pixels) >= 3, "hud.png appears uniform (missing HUD panel/text pixels)"

    def check_net_simulate(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["passed"] is True, f"net simulate failed: {res}"
        server_hash = res["server_state_sha256"]
        client_hashes = res["client_state_sha256"]
        assert len(client_hashes) == 2, f"expected 2 client hashes: {res}"
        assert client_hashes[0] == server_hash and client_hashes[1] == server_hash, (
            f"net simulate hash mismatch: server={server_hash} clients={client_hashes}"
        )

    def check_net_udp(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        assert doc["client_state_sha256"] == [
            doc["server_state_sha256"],
            doc["server_state_sha256"],
        ], doc

    # 1. Create robot_course template and validate with 0 problems.
    chain.step(
        "template-create",
        case.formora("game", "template", "--name", "robot_course", "--project", project),
        check=check_ok,
    )
    chain.step(
        "validate",
        case.formora("validate", "--project", project),
        check=check_validate_clean,
    )

    # 2. Build navmesh and find path from robot start to goal.
    chain.step(
        "nav-build",
        case.formora(
            "nav",
            "build",
            "--project",
            project,
            "--agent-radius",
            "0.3",
            "--agent-height",
            "1.8",
        ),
        check=check_ok,
    )
    chain.step(
        "nav-path",
        case.formora(
            "nav",
            "path",
            "--project",
            project,
            "--from",
            "1,0,0",
            "--to",
            "7.5,0,0",
        ),
        check=check_nav_path,
    )

    # 3. Autonomous BT clears course within 3600 ticks, won == true, records replay.
    chain.step(
        "play-run",
        case.formora(
            "play",
            "run",
            "--project",
            project,
            "--ticks",
            str(MAX_PLAY_TICKS),
            "--seed",
            str(SEED),
            "--record",
            replay_path,
        ),
        check=check_autonomous_win,
    )
    chain.step(
        "play-state-won",
        case.formora(
            "play",
            "state",
            "--project",
            project,
            "--at-tick",
            str(MAX_PLAY_TICKS),
            "--seed",
            str(SEED),
        ),
        check=check_end_state_won,
    )

    # 4. Replay verification: all checkpoint hashes match.
    chain.step(
        "play-replay",
        case.formora("play", "replay", "--project", project, "--replay", replay_path),
        check=check_replay_ok,
    )

    # 5. Save at tick 300, inspect, resume 3300 ticks, match Step 3 final hash.
    chain.step(
        "save-write",
        case.formora(
            "save",
            "write",
            "--project",
            project,
            "--at-tick",
            str(SAVE_AT_TICK),
            "--seed",
            str(SEED),
            "--output",
            save_path,
        ),
        check=check_ok,
    )
    chain.step(
        "save-inspect",
        case.formora("save", "inspect", "--file", save_path),
        check=check_save_inspect,
    )
    chain.step(
        "play-run-from-save",
        case.formora(
            "play",
            "run",
            "--project",
            project,
            "--from-save",
            save_path,
            "--ticks",
            str(MAX_PLAY_TICKS - SAVE_AT_TICK),
        ),
        check=check_resumed_matches_straight,
    )

    # 6. Render 60.0s audio mix and verify duration + audible peak.
    chain.step(
        "audio-render",
        case.formora(
            "audio",
            "render",
            "--project",
            project,
            "--ticks",
            str(MAX_PLAY_TICKS),
            "--seed",
            str(SEED),
            "--output",
            mix_path,
        ),
        check=check_audio_mix,
    )
    chain.step(
        "audio-measure",
        case.formora("audio", "measure", "--file", mix_path),
        check=check_audio_mix,
    )

    # 7. UI layout at winning tick shows win text; UI render produces valid non-uniform 1280x720 PNG.
    chain.step(
        "ui-layout",
        case.formora(
            "ui",
            "layout",
            "--project",
            project,
            "--id",
            "hud",
            "--width",
            str(HUD_WIDTH),
            "--height",
            str(HUD_HEIGHT),
            "--at-tick",
            str(MAX_PLAY_TICKS),
            "--seed",
            str(SEED),
        ),
        check=check_ui_layout_win,
    )
    chain.step(
        "ui-render",
        case.formora(
            "ui",
            "render",
            "--project",
            project,
            "--id",
            "hud",
            "--width",
            str(HUD_WIDTH),
            "--height",
            str(HUD_HEIGHT),
            "--at-tick",
            str(MAX_PLAY_TICKS),
            "--seed",
            str(SEED),
            "--output",
            str(hud_png),
        ),
        check=check_ui_render_png,
    )

    # 8. Simulated lossy network converges on identical server + 2 client hashes.
    chain.step(
        "net-simulate",
        case.formora(
            "net",
            "simulate",
            "--project",
            project,
            "--clients",
            "2",
            "--ticks",
            "1200",
            "--latency-ms",
            "100",
            "--jitter-ms",
            "20",
            "--loss",
            "0.05",
            "--seed",
            str(SEED),
        ),
        check=check_net_simulate,
    )

    # 9. Real 3-process loopback UDP serve + 2 joins exit 0 with identical hashes.
    chain.step(
        "net-udp-loopback",
        [sys.executable, str(udp_driver), case.formora()[0], project, str(chain.dir)],
        timeout=60.0,
        check=check_net_udp,
    )
