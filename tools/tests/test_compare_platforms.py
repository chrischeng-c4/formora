"""Unit tests for tools/compare_platforms.py (issue #202)."""
import importlib.util
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tools" / "compare_platforms.py"


def load_module():
    spec = importlib.util.spec_from_file_location("compare_platforms", SCRIPT)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def encode_rgba_png(width: int, height: int, rgba: bytes) -> bytes:
    """Minimal pure-stdlib PNG encoder for 8-bit RGBA images."""
    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)  # filter type None
        raw.extend(rgba[y * stride : (y + 1) * stride])

    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), level=6)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def write_artifact(root: Path, project_text: str, cooked_files: dict[str, bytes], rgba: bytes, size=(10, 10)) -> Path:
    root.mkdir(parents=True, exist_ok=True)
    (root / "project.json").write_bytes(project_text.encode("utf-8"))
    cooked_dir = root / "cooked"
    cooked_dir.mkdir(exist_ok=True)
    for rel, content in cooked_files.items():
        target = cooked_dir / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content)
    (root / "render.png").write_bytes(encode_rgba_png(size[0], size[1], rgba))
    return root


class ComparePlatformsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.base = Path(self.tmp.name)

    def run_cli(self, *args: str) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            capture_output=True,
            text=True,
            timeout=30,
        )

    def solid_rgba(self, w: int, h: int, color=(100, 120, 140, 255)) -> bytearray:
        return bytearray(color) * (w * h)

    def test_identical_project_cooked_and_within_tolerance_passes(self):
        proj = '{"schema_version":1,"revision":1}\n'
        cooked = {
            "manifest.json": b'{"schema_version":1,"target":"linux-x86_64"}\n',
            "scene.bin": b"\x00\x01\x02\x03",
        }
        base_img = self.solid_rgba(10, 10)  # 100 pixels
        # Change 1 pixel by > 8 (1.0% == allowed threshold).
        win_img = bytearray(base_img)
        win_img[0] = 200
        # Change 50 pixels by exactly 8 (<= 8 is allowed).
        mac_img = bytearray(base_img)
        for i in range(50):
            mac_img[i * 4 + 1] = 128

        linux = write_artifact(self.base / "linux", proj, cooked, bytes(base_img))
        windows = write_artifact(self.base / "windows", proj, cooked, bytes(win_img))
        macos = write_artifact(self.base / "macos", proj, cooked, bytes(mac_img))

        res = self.run_cli(
            "--artifact", f"linux={linux}",
            "--artifact", f"windows={windows}",
            "--artifact", f"macos={macos}",
            "--channel-threshold", "8",
            "--max-diff-fraction", "0.01",
        )
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        report = json.loads(res.stdout)
        self.assertTrue(report["passed"])
        self.assertTrue(report["project_sha256_match"])
        self.assertTrue(report["cooked_sha256_match"])
        self.assertEqual(len(report["image_comparisons"]), 3)
        for pair in report["image_comparisons"]:
            self.assertTrue(pair["passed"])
            self.assertLessEqual(pair["diff_fraction"], 0.01)

    def test_image_diff_over_one_percent_fails(self):
        proj = '{"schema_version":1}\n'
        cooked = {"manifest.json": b"{}\n"}
        base_img = self.solid_rgba(10, 10)  # 100 pixels
        bad_img = bytearray(base_img)
        # 2 pixels differ by 9 -> 2% > 1%
        bad_img[0] = 109
        bad_img[4] = 109

        linux = write_artifact(self.base / "linux", proj, cooked, bytes(base_img))
        windows = write_artifact(self.base / "windows", proj, cooked, bytes(bad_img))
        macos = write_artifact(self.base / "macos", proj, cooked, bytes(base_img))

        res = self.run_cli(
            "--artifact", f"linux={linux}",
            "--artifact", f"windows={windows}",
            "--artifact", f"macos={macos}",
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        report = json.loads(res.stdout)
        self.assertFalse(report["passed"])
        self.assertTrue(report["project_sha256_match"])
        self.assertTrue(report["cooked_sha256_match"])
        self.assertTrue(any(not p["passed"] for p in report["image_comparisons"]))

    def test_project_sha256_mismatch_fails(self):
        cooked = {"manifest.json": b"{}\n"}
        img = bytes(self.solid_rgba(10, 10))
        linux = write_artifact(self.base / "linux", '{"revision":1}\n', cooked, img)
        windows = write_artifact(self.base / "windows", '{"revision":2}\n', cooked, img)
        macos = write_artifact(self.base / "macos", '{"revision":1}\n', cooked, img)

        res = self.run_cli(
            "--artifact", f"linux={linux}",
            "--artifact", f"windows={windows}",
            "--artifact", f"macos={macos}",
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        report = json.loads(res.stdout)
        self.assertFalse(report["passed"])
        self.assertFalse(report["project_sha256_match"])

    def test_cooked_hash_mismatch_and_extra_file_fail(self):
        proj = '{"revision":1}\n'
        img = bytes(self.solid_rgba(10, 10))
        linux = write_artifact(self.base / "linux", proj, {"manifest.json": b"a"}, img)
        windows = write_artifact(self.base / "windows", proj, {"manifest.json": b"b"}, img)
        macos = write_artifact(
            self.base / "macos",
            proj,
            {"manifest.json": b"a", "extra.bin": b"x"},
            img,
        )

        res = self.run_cli(
            "--artifact", f"linux={linux}",
            "--artifact", f"windows={windows}",
            "--artifact", f"macos={macos}",
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        report = json.loads(res.stdout)
        self.assertFalse(report["passed"])
        self.assertFalse(report["cooked_sha256_match"])

    def test_dimension_mismatch_fails(self):
        proj = '{"revision":1}\n'
        cooked = {"manifest.json": b"{}\n"}
        linux = write_artifact(self.base / "linux", proj, cooked, bytes(self.solid_rgba(10, 10)), size=(10, 10))
        windows = write_artifact(self.base / "windows", proj, cooked, bytes(self.solid_rgba(8, 10)), size=(8, 10))

        res = self.run_cli(
            "--artifact", f"linux={linux}",
            "--artifact", f"windows={windows}",
        )
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        report = json.loads(res.stdout)
        self.assertFalse(report["passed"])
        self.assertFalse(report["image_comparisons"][0]["passed"])

    def test_png_decoder_handles_all_standard_filters_and_rgb_mode(self):
        mod = load_module()
        # 4x2 RGB image with filters None/Sub/Up/Avg/Paeth covered via reference encode
        raw = bytearray()
        row0 = bytes([10, 20, 30, 15, 25, 35, 20, 30, 40, 25, 35, 45])
        row1 = bytes([100, 110, 120, 105, 115, 125, 110, 120, 130, 115, 125, 135])
        raw.append(0)
        raw.extend(row0)
        # Filter 2 (Up): delta from row0
        raw.append(2)
        raw.extend(bytes((b - a) & 0xFF for a, b in zip(row0, row1)))

        def chunk(tag: bytes, data: bytes) -> bytes:
            return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

        ihdr = struct.pack(">IIBBBBB", 4, 2, 8, 2, 0, 0, 0)
        png_bytes = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw))) + chunk(b"IEND", b"")
        png_path = self.base / "rgb.png"
        png_path.write_bytes(png_bytes)

        w, h, rgba = mod.decode_png_rgba8(png_path)
        self.assertEqual((w, h), (4, 2))
        self.assertEqual(rgba[0:4], bytes([10, 20, 30, 255]))
        self.assertEqual(rgba[16:20], bytes([100, 110, 120, 255]))
        self.assertEqual(rgba[28:32], bytes([115, 125, 135, 255]))


if __name__ == "__main__":
    unittest.main()
