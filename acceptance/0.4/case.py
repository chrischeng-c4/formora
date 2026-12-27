"""0.4: animation and characters end-to-end acceptance case. See docs/acceptance.md and Epic #5."""

from __future__ import annotations

import json
import math

DURATION = 10.0
DURATION_TOL = 1.0 / 30.0
SAMPLE_TIMES = [0.0, 2.5, 5.0, 7.5, 10.0]
BONE_POS_TOL = 0.0001
HERO_FOOT_SLIDE_MAX = 0.005
REOPENED_FOOT_SLIDE_MAX = 0.006
EXPECTED_ACTIONS = ["run", "walk", "walk_run"]


def locomotion_graph() -> dict:
    """1D blend space locomotion graph: 1.4 m/s -> walk, 4.0 m/s -> run, with foot_lock."""
    return {
        "definition": {
            "initial_state": "move",
            "parameters": {"speed": 1.4},
            "states": [
                {
                    "kind": "blend_space_1d",
                    "name": "move",
                    "parameter": "speed",
                    "samples": [
                        {"action": "walk", "period": 1.0, "position": 1.4, "speed": 1.4},
                        {"action": "run", "period": 0.7, "position": 4.0, "speed": 4.0},
                    ],
                    "sync_phase": True,
                }
            ],
            "transitions": [],
            "foot_lock": {
                "enabled": True,
                "feet": [
                    {"bone": "foot.L", "contact_event": "contact.L", "chain_length": 2},
                    {"bone": "foot.R", "contact_event": "contact.R", "chain_length": 2},
                ],
            },
        }
    }


def speed_ramp_params() -> dict:
    """Linear speed ramp from 1.4 m/s (t=0) to 4.0 m/s (t=10)."""
    return {
        "parameters": [
            {"time": 0.0, "speed": 1.4},
            {"time": DURATION, "speed": 4.0},
        ]
    }


def _extract_bone_positions(output) -> dict[str, list[float]]:
    doc = output.json()
    assert doc["ok"] is True, doc
    bwp = doc["result"].get("bone_world_positions", {})
    assert "hero" in bwp and bwp["hero"], f"missing hero bone_world_positions: {doc['result']}"
    return bwp["hero"]


def define(case):
    # Chain 1: Epic #5 full 15-step hero locomotion + GLB round-trip acceptance.
    chain = case.chain("hero")
    hero_proj = str(chain.dir / "hero.formora")
    reopened_proj = str(chain.dir / "reopened.formora")
    hero_glb = str(chain.dir / "hero.glb")
    loco_json = chain.dir / "locomotion.json"
    params_json = chain.dir / "params.json"
    loco_json.write_text(json.dumps(locomotion_graph(), indent=2), encoding="utf-8")
    params_json.write_text(json.dumps(speed_ramp_params(), indent=2), encoding="utf-8")

    # Shared state captured across sample steps for step 14 comparison.
    hero_samples: dict[float, dict[str, list[float]]] = {}

    def check_ok(output):
        doc = output.json()
        assert doc["ok"] is True, f"expected ok=true: {doc}"

    def check_rig_validate(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["passed"] is True, res
        assert res["unbound_vertices"] == 0, f"expected 0 unbound vertices, got {res['unbound_vertices']}"

    def check_gait(expected_action: str, expected_duration: float):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            res = doc["result"]
            assert res["action"] == expected_action, res
            assert abs(res["duration"] - expected_duration) <= 1e-6, res
            assert doc.get("warnings", []) == [], f"unexpected gait warnings: {doc.get('warnings')}"

        return check

    def check_bake(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["action"] == "walk_run", res
        assert abs(res["duration"] - DURATION) <= 1e-6, res
        assert res["channel_count"] > 0 and res["step_count"] > 0, res

    def check_foot_slide(max_allowed: float, label: str):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            res = doc["result"]
            assert res["passed"] is True, f"{label} foot_slide failed: {res}"
            assert res["max_slide"] <= max_allowed, f"{label} max_slide {res['max_slide']} > {max_allowed}"
            feet = res["feet"]
            assert sorted(f["bone"] for f in feet) == ["foot.L", "foot.R"], feet
            for foot in feet:
                assert foot["intervals"] > 0, f"{label} {foot['bone']} had 0 contact intervals"
                assert foot["passed"] is True, f"{label} {foot['bone']} failed: {foot}"

        return check

    def check_export(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["format"] == "glb", res
        assert res["bytes"] > 0, res

    def check_import(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["rigs"] == ["hero"], f"expected rig ['hero'], got {res['rigs']}"
        assert sorted(res["actions"]) == EXPECTED_ACTIONS, f"unexpected actions: {res['actions']}"

    def check_reopened_query(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        actions = doc["result"]["actions"]
        assert sorted(a["action"] for a in actions) == EXPECTED_ACTIONS, actions
        walk_run = next(a for a in actions if a["action"] == "walk_run")
        length = walk_run["end"] - walk_run["start"]
        assert abs(length - DURATION) <= DURATION_TOL, (
            f"walk_run duration {length} outside {DURATION} +/- {DURATION_TOL}"
        )

    def capture_hero_sample(t: float):
        def check(output):
            hero_samples[t] = _extract_bone_positions(output)

        return check

    def compare_reopened_sample(t: float):
        def check(output):
            b_hero = hero_samples[t]
            b_reop = _extract_bone_positions(output)
            assert sorted(b_hero.keys()) == sorted(b_reop.keys()), (
                f"t={t} bone set mismatch: hero={sorted(b_hero)} reopened={sorted(b_reop)}"
            )
            max_diff = 0.0
            worst_bone = ""
            for bone, p1 in b_hero.items():
                p2 = b_reop[bone]
                d = math.dist(p1, p2)
                if d > max_diff:
                    max_diff = d
                    worst_bone = bone
            assert max_diff < BONE_POS_TOL, (
                f"t={t} bone {worst_bone} pos diff {max_diff:.6e} >= {BONE_POS_TOL}"
            )

        return check

    # 1. project init -> exit 0
    chain.step("init", case.formora("project", "init", "--project", hero_proj), check=check_ok)
    # 2. rig template biped
    chain.step(
        "rig-template",
        case.formora(
            "rig",
            "template",
            "--project",
            hero_proj,
            "--kind",
            "biped",
            "--rig",
            "hero",
            "--mesh",
            "body",
            "--height",
            "1.8",
        ),
        check=check_ok,
    )
    # 3. rig bind dual_quaternion
    chain.step(
        "rig-bind",
        case.formora(
            "rig",
            "bind",
            "--project",
            hero_proj,
            "--rig",
            "hero",
            "--mesh",
            "body",
            "--method",
            "dual_quaternion",
        ),
        check=check_ok,
    )
    # 4. rig weights-auto max-influences 4
    chain.step(
        "rig-weights-auto",
        case.formora(
            "rig",
            "weights-auto",
            "--project",
            hero_proj,
            "--mesh",
            "body",
            "--max-influences",
            "4",
        ),
        check=check_ok,
    )
    # 5. rig validate -> exit 0, unbound 0
    chain.step(
        "rig-validate",
        case.formora("rig", "validate", "--project", hero_proj, "--rig", "hero"),
        check=check_rig_validate,
    )
    # 6. anim gait-generate walk
    chain.step(
        "gait-walk",
        case.formora(
            "anim",
            "gait-generate",
            "--project",
            hero_proj,
            "--rig",
            "hero",
            "--action",
            "walk",
            "--stride",
            "1.4",
            "--duration",
            "1.0",
            "--stance",
            "0.6",
            "--lift",
            "0.12",
        ),
        check=check_gait("walk", 1.0),
    )
    # 7. anim gait-generate run
    chain.step(
        "gait-run",
        case.formora(
            "anim",
            "gait-generate",
            "--project",
            hero_proj,
            "--rig",
            "hero",
            "--action",
            "run",
            "--stride",
            "2.8",
            "--duration",
            "0.7",
            "--stance",
            "0.4",
            "--lift",
            "0.25",
        ),
        check=check_gait("run", 0.7),
    )
    # 8. anim graph-set locomotion (1D blend space 1.4..4.0 + foot_lock)
    chain.step(
        "graph-set",
        case.formora(
            "anim",
            "graph-set",
            "--project",
            hero_proj,
            "--graph",
            "locomotion",
            "--input",
            str(loco_json),
        ),
        check=check_ok,
    )
    # 9. anim bake walk_run 10s speed ramp 1.4 -> 4.0 m/s
    chain.step(
        "bake",
        case.formora(
            "anim",
            "bake",
            "--project",
            hero_proj,
            "--rig",
            "hero",
            "--graph",
            "locomotion",
            "--action",
            "walk_run",
            "--duration",
            "10",
            "--input",
            str(params_json),
        ),
        check=check_bake,
        timeout=120.0,
    )
    # 10. anim foot-slide hero <= 0.005 m
    chain.step(
        "foot-slide-hero",
        case.formora(
            "anim",
            "foot-slide",
            "--project",
            hero_proj,
            "--rig",
            "hero",
            "--action",
            "walk_run",
            "--feet",
            "foot.L,foot.R",
            "--max",
            str(HERO_FOOT_SLIDE_MAX),
        ),
        check=check_foot_slide(HERO_FOOT_SLIDE_MAX, "hero"),
    )
    # 11. io export glb with walk,run,walk_run
    chain.step(
        "export-glb",
        case.formora(
            "io",
            "export",
            "--project",
            hero_proj,
            "--ids",
            "body",
            "--actions",
            "walk,run,walk_run",
            "--format",
            "glb",
            "--output",
            hero_glb,
        ),
        check=check_export,
    )
    # 12. project init reopened + io import hero.glb
    chain.step("reopened-init", case.formora("project", "init", "--project", reopened_proj), check=check_ok)
    chain.step(
        "import-glb",
        case.formora("io", "import", "--project", reopened_proj, "--file", hero_glb),
        check=check_import,
    )
    # 13. anim query reopened -> 3 actions, walk_run duration 10 +/- 1/30 s
    chain.step(
        "reopened-query",
        case.formora("anim", "query", "--project", reopened_proj, "--limit", "1"),
        check=check_reopened_query,
    )
    # 14. anim sample at t=0, 2.5, 5, 7.5, 10 s -> world bone pos diff < 0.0001 m
    for t in SAMPLE_TIMES:
        tag = str(t).replace(".", "_")
        chain.step(
            f"sample-hero-{tag}",
            case.formora("anim", "sample", "--project", hero_proj, "--action", "walk_run", "--time", str(t)),
            check=capture_hero_sample(t),
        )
        chain.step(
            f"sample-reopened-{tag}",
            case.formora("anim", "sample", "--project", reopened_proj, "--action", "walk_run", "--time", str(t)),
            check=compare_reopened_sample(t),
        )
    # 15. anim foot-slide reopened <= 0.006 m (with preserved foot.L/foot.R & contact events)
    chain.step(
        "foot-slide-reopened",
        case.formora(
            "anim",
            "foot-slide",
            "--project",
            reopened_proj,
            "--rig",
            "hero",
            "--action",
            "walk_run",
            "--feet",
            "foot.L,foot.R",
            "--max",
            str(REOPENED_FOOT_SLIDE_MAX),
        ),
        check=check_foot_slide(REOPENED_FOOT_SLIDE_MAX, "reopened"),
    )

    # Chain 2: #161 IK/constraints + #164 retargeting & root-motion end-to-end checks.
    extras = case.chain("ik_retarget")
    extras_proj = str(extras.dir / "extras.formora")
    ik_constraint_json = json.dumps(
        {
            "bone": "shin.L",
            "chain_length": 2,
            "id": "ik_leg_l",
            "influence": 1.0,
            "rig": "hero",
            "target": "foot_target",
            "type": "ik",
        }
    )

    def check_match_pose(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["to"] == "fk" and res["updated_bones"] == ["thigh.L", "shin.L"], res

    def check_retarget_apply(output):
        doc = output.json()
        assert doc["ok"] is True, doc
        res = doc["result"]
        assert res["new_action"] == "giant_walk", res
        assert abs(res["leg_length_ratio"] - 2.0) <= 1e-3, res
        assert res["channel_count"] > 0 and res["key_count"] > 0, res

    def check_root_motion(expected_action: str, mode: str | None = None):
        def check(output):
            doc = output.json()
            assert doc["ok"] is True, doc
            res = doc["result"]
            assert res["new_action"] == expected_action, res
            assert res["root_bone"] == "root" and res["hips_bone"] == "hips", res
            if mode is not None:
                assert res["mode"] == mode, res

        return check

    extras.step("init", case.formora("project", "init", "--project", extras_proj), check=check_ok)
    extras.step(
        "template-hero",
        case.formora(
            "rig",
            "template",
            "--project",
            extras_proj,
            "--kind",
            "biped",
            "--rig",
            "hero",
            "--mesh",
            "body",
            "--height",
            "1.8",
        ),
        check=check_ok,
    )
    extras.step(
        "template-giant",
        case.formora(
            "rig",
            "template",
            "--project",
            extras_proj,
            "--kind",
            "biped",
            "--rig",
            "giant",
            "--mesh",
            "giant_body",
            "--height",
            "3.6",
        ),
        check=check_ok,
    )
    extras.step(
        "ik-target",
        case.formora(
            "scene",
            "create",
            "--project",
            extras_proj,
            "--id",
            "foot_target",
            "--kind",
            "empty",
            "--translation",
            "0.1,0.0,0.2",
        ),
        check=check_ok,
    )
    extras.step(
        "ik-add",
        case.formora("constraint", "add", "--project", extras_proj, "--input", ik_constraint_json),
        check=check_ok,
    )
    extras.step(
        "ik-match-fk",
        case.formora(
            "rig",
            "match-pose",
            "--project",
            extras_proj,
            "--rig",
            "hero",
            "--constraint",
            "ik_leg_l",
            "--to",
            "fk",
        ),
        check=check_match_pose,
    )
    extras.step(
        "gait-walk",
        case.formora(
            "anim",
            "gait-generate",
            "--project",
            extras_proj,
            "--rig",
            "hero",
            "--action",
            "walk",
            "--stride",
            "1.4",
            "--duration",
            "1.0",
            "--stance",
            "0.6",
            "--lift",
            "0.12",
        ),
        check=check_gait("walk", 1.0),
    )
    extras.step(
        "retarget-map",
        case.formora(
            "retarget",
            "map-set",
            "--project",
            extras_proj,
            "--map",
            "h2g",
            "--source",
            "hero",
            "--target",
            "giant",
            "--auto",
            "true",
        ),
        check=check_ok,
    )
    extras.step(
        "retarget-apply",
        case.formora(
            "retarget",
            "apply",
            "--project",
            extras_proj,
            "--map",
            "h2g",
            "--action",
            "walk",
            "--new-action",
            "giant_walk",
            "--foot-lock",
            "true",
        ),
        check=check_retarget_apply,
    )
    extras.step(
        "rm-extract",
        case.formora(
            "anim",
            "root-motion-extract",
            "--project",
            extras_proj,
            "--rig",
            "hero",
            "--action",
            "walk",
            "--new-action",
            "walk_rm",
            "--axes",
            "xy,yaw",
        ),
        check=check_root_motion("walk_rm"),
    )
    extras.step(
        "rm-remove",
        case.formora(
            "anim",
            "root-motion-remove",
            "--project",
            extras_proj,
            "--rig",
            "hero",
            "--action",
            "walk_rm",
            "--new-action",
            "walk_ip",
            "--mode",
            "in_place",
        ),
        check=check_root_motion("walk_ip", "in_place"),
    )
