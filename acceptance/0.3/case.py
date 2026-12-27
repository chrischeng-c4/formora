"""0.3: materials and rendering end-to-end acceptance case. See docs/acceptance.md and Milestone #4."""

from __future__ import annotations

import json
from pathlib import Path


def define(case):
    # Chain 1: Cornell box end-to-end steps 1..9
    cornell = case.chain("cornell")
    project = str(cornell.dir / "cornell.formora")
    ops_file = str(case.root / "acceptance" / "0.3" / "cornell.ops.json")
    rt_exr = str(cornell.dir / "rt.exr")
    pt_exr = str(cornell.dir / "pt.exr")
    pt_rerun_exr = str(cornell.dir / "pt_rerun.exr")
    pt_png = str(cornell.dir / "pt.png")

    def check_ok(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"

    def check_material_compile(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"
        result = doc["result"]
        wgsl = result.get("wgsl", "")
        assert isinstance(wgsl, str) and len(wgsl) > 0, f"missing WGSL output: {result}"
        node_count = result.get("node_count") or result.get("stats", {}).get("node_count", 0)
        assert node_count > 0, f"expected node_count > 0, got {result}"

    def check_render_file(path_str: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, f"expected ok=true: {doc}"
            p = Path(path_str)
            assert p.is_file() and p.stat().st_size > 0, f"expected non-empty file {p}"

        return check

    def check_compare_ok(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"
        assert doc["result"]["passed"] is True, f"image compare did not pass: {doc['result']}"

    def check_image_info_512(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"
        result = doc["result"]
        assert result["width"] == 512 and result["height"] == 512, f"expected 512x512, got {result}"

    # 1. project init -> exit code 0
    cornell.step("init", case.formora("project", "init", "--project", project), check=check_ok)

    # 2. batch cornell.ops.json -> ok=true
    cornell.step(
        "batch",
        case.formora("batch", "--project", project, "--input", ops_file),
        check=check_ok,
    )

    # 3. material compile wall -> WGSL node count > 0
    cornell.step(
        "material-compile",
        case.formora("material", "compile", "--project", project, "--id", "wall"),
        check=check_material_compile,
    )

    # 4. Real-time linear EXR (fixed exposure, lens effects off, GI on)
    cornell.step(
        "render-rt",
        case.formora(
            "render",
            "image",
            "--project",
            project,
            "--view",
            "camera:main",
            "--width",
            "512",
            "--height",
            "512",
            "--passes",
            "color",
            "--output",
            rt_exr,
        ),
        check=check_render_file(rt_exr),
        timeout=180.0,
    )

    # 5. Path tracer linear EXR (512x512, 1024 spp, seed 1)
    cornell.step(
        "render-pt",
        case.formora(
            "render",
            "image",
            "--project",
            project,
            "--view",
            "camera:main",
            "--width",
            "512",
            "--height",
            "512",
            "--engine",
            "path",
            "--spp",
            "1024",
            "--seed",
            "1",
            "--output",
            pt_exr,
        ),
        check=check_render_file(pt_exr),
        timeout=600.0,
    )

    # 6. image compare mean_rel <= 0.15
    cornell.step(
        "compare-mean-rel",
        case.formora(
            "image",
            "compare",
            "--a",
            rt_exr,
            "--b",
            pt_exr,
            "--metric",
            "mean_rel",
            "--max",
            "0.15",
        ),
        check=check_compare_ok,
    )

    # 7. image compare ssim >= 0.85
    cornell.step(
        "compare-ssim",
        case.formora(
            "image",
            "compare",
            "--a",
            rt_exr,
            "--b",
            pt_exr,
            "--metric",
            "ssim",
            "--min",
            "0.85",
        ),
        check=check_compare_ok,
    )

    # 8. Deterministic path tracer rerun with same seed 1 -> max_abs == 0
    cornell.step(
        "render-pt-rerun",
        case.formora(
            "render",
            "image",
            "--project",
            project,
            "--view",
            "camera:main",
            "--width",
            "512",
            "--height",
            "512",
            "--engine",
            "path",
            "--spp",
            "1024",
            "--seed",
            "1",
            "--output",
            pt_rerun_exr,
        ),
        check=check_render_file(pt_rerun_exr),
        timeout=600.0,
    )
    cornell.step(
        "compare-determinism",
        case.formora(
            "image",
            "compare",
            "--a",
            pt_exr,
            "--b",
            pt_rerun_exr,
            "--metric",
            "max_abs",
            "--max",
            "0",
        ),
        check=check_compare_ok,
    )

    # 9. Convert EXR -> PNG (standard view transform) and verify image info reports 512x512
    cornell.step(
        "convert-png",
        case.formora(
            "image",
            "convert",
            "--file",
            pt_exr,
            "--transform",
            "standard",
            "--output",
            pt_png,
        ),
        check=check_render_file(pt_png),
    )
    cornell.step(
        "image-info",
        case.formora("image", "info", "--file", pt_png),
        check=check_image_info_512,
    )

    # Chain 2: Step 10 — render regression suite (runs in parallel with Cornell chain)
    suite = case.chain("suite")
    manifest = str(case.root / "tests" / "render" / "suite.json")
    report_path = suite.dir / "report.json"

    def check_suite_report(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"
        assert report_path.is_file(), f"missing suite report {report_path}"
        report = json.loads(report_path.read_text(encoding="utf-8"))
        assert report.get("failed", 1) == 0, f"expected failed=0, got {report}"
        for entry in report.get("cases", []):
            if entry.get("status") == "skipped":
                assert entry.get("reason"), f"skipped case missing explicit reason: {entry}"

    suite.step(
        "render-suite",
        case.formora("render", "suite", "--manifest", manifest, "--report", str(report_path)),
        check=check_suite_report,
        timeout=180.0,
    )
