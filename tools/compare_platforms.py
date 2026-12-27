#!/usr/bin/env python3
"""Compare project.json, cooked/ trees, and rendered PNGs across platforms.

Pure Python standard library implementation (no Pillow/NumPy required).
Usage:
  python3 tools/compare_platforms.py \
    --artifact linux=path/to/linux \
    --artifact windows=path/to/windows \
    --artifact macos=path/to/macos \
    [--channel-threshold 8] \
    [--max-diff-fraction 0.01]
"""
from __future__ import annotations

import argparse
import hashlib
import itertools
import json
from pathlib import Path
import struct
import sys
import zlib


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def hash_tree(directory: Path) -> dict[str, str]:
    """Return sorted POSIX relative path -> lowercase SHA-256 hex for every file under directory."""
    if not directory.is_dir():
        raise FileNotFoundError(f"missing directory: {directory}")
    entries: dict[str, str] = {}
    files = sorted(
        (p for p in directory.rglob("*") if p.is_file()),
        key=lambda p: p.relative_to(directory).as_posix(),
    )
    for path in files:
        rel = path.relative_to(directory).as_posix()
        entries[rel] = sha256_file(path)
    return entries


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


def decode_png_rgba8(path: Path) -> tuple[int, int, bytes]:
    """Decode a non-interlaced 8-bit PNG (Gray, RGB, Gray+Alpha, or RGBA) to RGBA8 bytes."""
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{path}: invalid PNG signature")
    offset = 8
    ihdr = None
    idat_parts: list[bytes] = []
    while offset + 8 <= len(data):
        length, tag = struct.unpack(">I4s", data[offset : offset + 8])
        offset += 8
        payload = data[offset : offset + length]
        offset += length + 4  # skip CRC
        if len(payload) != length:
            raise ValueError(f"{path}: truncated chunk {tag!r}")
        if tag == b"IHDR":
            ihdr = struct.unpack(">IIBBBBB", payload)
        elif tag == b"IDAT":
            idat_parts.append(payload)
        elif tag == b"IEND":
            break
    if ihdr is None:
        raise ValueError(f"{path}: missing IHDR chunk")
    width, height, bit_depth, color_type, compression, filter_method, interlace = ihdr
    if width == 0 or height == 0:
        raise ValueError(f"{path}: invalid dimensions {width}x{height}")
    if bit_depth != 8:
        raise ValueError(f"{path}: unsupported bit depth {bit_depth} (expected 8)")
    if compression != 0 or filter_method != 0 or interlace != 0:
        raise ValueError(f"{path}: unsupported PNG compression/filter/interlace mode")
    channels_by_type = {0: 1, 2: 3, 4: 2, 6: 4}
    if color_type not in channels_by_type:
        raise ValueError(f"{path}: unsupported color type {color_type}")
    bpp = channels_by_type[color_type]
    raw = zlib.decompress(b"".join(idat_parts))
    stride = width * bpp
    expected_len = height * (1 + stride)
    if len(raw) != expected_len:
        raise ValueError(f"{path}: decoded length {len(raw)} != expected {expected_len}")

    decoded = bytearray(height * stride)
    prev_row = bytes(stride)
    pos = 0
    for y in range(height):
        flt = raw[pos]
        pos += 1
        src = raw[pos : pos + stride]
        pos += stride
        row = bytearray(stride)
        if flt == 0:
            row[:] = src
        elif flt == 1:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                row[i] = (src[i] + left) & 0xFF
        elif flt == 2:
            for i in range(stride):
                row[i] = (src[i] + prev_row[i]) & 0xFF
        elif flt == 3:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up = prev_row[i]
                row[i] = (src[i] + ((left + up) >> 1)) & 0xFF
        elif flt == 4:
            for i in range(stride):
                left = row[i - bpp] if i >= bpp else 0
                up = prev_row[i]
                up_left = prev_row[i - bpp] if i >= bpp else 0
                row[i] = (src[i] + _paeth(left, up, up_left)) & 0xFF
        else:
            raise ValueError(f"{path}: unsupported PNG filter type {flt}")
        decoded[y * stride : (y + 1) * stride] = row
        prev_row = bytes(row)

    if color_type == 6:
        return width, height, bytes(decoded)
    rgba = bytearray(width * height * 4)
    if color_type == 2:
        for i in range(width * height):
            s = i * 3
            d = i * 4
            rgba[d] = decoded[s]
            rgba[d + 1] = decoded[s + 1]
            rgba[d + 2] = decoded[s + 2]
            rgba[d + 3] = 255
    elif color_type == 0:
        for i in range(width * height):
            g = decoded[i]
            d = i * 4
            rgba[d] = g
            rgba[d + 1] = g
            rgba[d + 2] = g
            rgba[d + 3] = 255
    elif color_type == 4:
        for i in range(width * height):
            s = i * 2
            d = i * 4
            g = decoded[s]
            rgba[d] = g
            rgba[d + 1] = g
            rgba[d + 2] = g
            rgba[d + 3] = decoded[s + 1]
    return width, height, bytes(rgba)


def compare_images(
    a_name: str,
    a_img: tuple[int, int, bytes],
    b_name: str,
    b_img: tuple[int, int, bytes],
    channel_threshold: int,
    max_diff_fraction: float,
) -> dict:
    aw, ah, apx = a_img
    bw, bh, bpx = b_img
    if (aw, ah) != (bw, bh):
        return {
            "a": a_name,
            "b": b_name,
            "passed": False,
            "error": f"dimension mismatch: {aw}x{ah} vs {bw}x{bh}",
            "diff_pixels": None,
            "total_pixels": None,
            "diff_fraction": None,
        }
    total = aw * ah
    diff_pixels = 0
    max_channel_delta = 0
    for i in range(0, total * 4, 4):
        d = max(
            abs(apx[i] - bpx[i]),
            abs(apx[i + 1] - bpx[i + 1]),
            abs(apx[i + 2] - bpx[i + 2]),
            abs(apx[i + 3] - bpx[i + 3]),
        )
        if d > max_channel_delta:
            max_channel_delta = d
        if d > channel_threshold:
            diff_pixels += 1
    diff_fraction = diff_pixels / total
    return {
        "a": a_name,
        "b": b_name,
        "passed": diff_fraction <= max_diff_fraction,
        "width": aw,
        "height": ah,
        "diff_pixels": diff_pixels,
        "total_pixels": total,
        "diff_fraction": diff_fraction,
        "max_channel_delta": max_channel_delta,
        "channel_threshold": channel_threshold,
        "max_diff_fraction": max_diff_fraction,
    }


def parse_artifact_spec(spec: str) -> tuple[str, Path]:
    if "=" not in spec:
        raise argparse.ArgumentTypeError(f"artifact must be NAME=PATH, got {spec!r}")
    name, raw_path = spec.split("=", 1)
    name = name.strip()
    if not name or not raw_path:
        raise argparse.ArgumentTypeError(f"artifact must be NAME=PATH, got {spec!r}")
    return name, Path(raw_path)


def compare_artifacts(
    artifacts: list[tuple[str, Path]],
    channel_threshold: int = 8,
    max_diff_fraction: float = 0.01,
) -> dict:
    if len(artifacts) < 2:
        raise ValueError("at least 2 artifacts are required for comparison")
    project_hashes: dict[str, str] = {}
    cooked_hashes: dict[str, dict[str, str]] = {}
    images: dict[str, tuple[int, int, bytes]] = {}
    for name, directory in artifacts:
        project_hashes[name] = sha256_file(directory / "project.json")
        cooked_hashes[name] = hash_tree(directory / "cooked")
        images[name] = decode_png_rgba8(directory / "render.png")

    project_sha256_match = len(set(project_hashes.values())) == 1
    first_cooked = next(iter(cooked_hashes.values()))
    cooked_sha256_match = all(h == first_cooked for h in cooked_hashes.values())

    image_comparisons = []
    for (name_a, _), (name_b, _) in itertools.combinations(artifacts, 2):
        image_comparisons.append(
            compare_images(
                name_a,
                images[name_a],
                name_b,
                images[name_b],
                channel_threshold=channel_threshold,
                max_diff_fraction=max_diff_fraction,
            )
        )

    passed = (
        project_sha256_match
        and cooked_sha256_match
        and all(entry["passed"] for entry in image_comparisons)
    )
    return {
        "passed": passed,
        "project_sha256_match": project_sha256_match,
        "project_sha256": project_hashes,
        "cooked_sha256_match": cooked_sha256_match,
        "cooked_files": cooked_hashes,
        "image_comparisons": image_comparisons,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--artifact",
        action="append",
        required=True,
        type=parse_artifact_spec,
        help="Platform artifact directory as NAME=PATH (pass at least twice).",
    )
    parser.add_argument("--channel-threshold", type=int, default=8)
    parser.add_argument("--max-diff-fraction", type=float, default=0.01)
    args = parser.parse_args(argv)

    try:
        report = compare_artifacts(
            args.artifact,
            channel_threshold=args.channel_threshold,
            max_diff_fraction=args.max_diff_fraction,
        )
    except Exception as exc:  # noqa: BLE001 - report clean failure JSON
        print(json.dumps({"passed": False, "error": str(exc)}, indent=2))
        return 1

    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
