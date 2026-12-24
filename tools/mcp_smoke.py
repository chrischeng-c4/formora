#!/usr/bin/env python3
"""Check the built server with the official Python MCP client (mcp==2.3.0)."""
import argparse
import asyncio
import importlib.metadata
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from jsonschema import Draft202012Validator


async def run(binary):
    with tempfile.TemporaryDirectory(prefix="formora-sdk-test-") as directory:
        scene = Path(directory) / "scene.json"
        subprocess.run(
            [str(binary), "scene", "init", "--scene", str(scene), "--demo-room"],
            check=True, capture_output=True, text=True,
        )
        parameters = StdioServerParameters(
            command=str(binary), args=["mcp", "--scene", str(scene)]
        )
        async with stdio_client(parameters) as (reader, writer):
            async with ClientSession(reader, writer, read_timeout_seconds=10) as client:
                initialized = await client.initialize()
                listed = await client.list_tools()
                assert {t.name for t in listed.tools} == {"scene_inspect", "scene_apply", "scene_undo", "scene_diagnose", "model_package_schema", "model_import", "material_project_schema", "material_inspect", "material_sample", "material_import", "usd_export"}
                for tool in listed.tools:
                    Draft202012Validator.check_schema(tool.input_schema)
                package_schemas = await client.call_tool("model_package_schema", {})
                assert not package_schemas.is_error
                for package_schema in package_schemas.structured_content.values():
                    Draft202012Validator.check_schema(package_schema)
                missing_package = await client.call_tool("model_import", {
                    "manifest": str(Path(directory) / "missing-manifest.json"),
                    "expected_manifest_sha256": "0" * 64,
                    "output": str(Path(directory) / "unused-model-output"),
                })
                assert missing_package.is_error
                Draft202012Validator(package_schemas.structured_content["receipt"]).validate(missing_package.structured_content)
                assert missing_package.structured_content["error"]["code"] == "manifest_missing"
                assert "saved_location" not in missing_package.structured_content
                material_schemas = await client.call_tool("material_project_schema", {})
                assert not material_schemas.is_error
                contracts = material_schemas.structured_content
                for contract in contracts.values():
                    Draft202012Validator.check_schema(contract)
                fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/texture"
                project_bytes = (fixture / "project.json").read_bytes()
                Draft202012Validator(contracts["project"]).validate(json.loads(project_bytes))
                Draft202012Validator(contracts["source"]).validate(json.loads((fixture / "uv_panel.scene.json").read_bytes()))
                before_sampling = scene.read_bytes()
                sampled = await client.call_tool("material_sample", {
                    "project": str(fixture / "project.json"),
                    "expected_project_sha256": hashlib.sha256(project_bytes).hexdigest(),
                    "samples": [{"entity": "mesh", "face": {"kind": "polygon", "id": "p0001"}, "uv": uv}
                                for uv in [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]]],
                })
                assert not sampled.is_error
                Draft202012Validator(contracts["receipt"]).validate(sampled.structured_content)
                assert [s["rgba8"] for s in sampled.structured_content["samples"]] == [
                    [0, 0, 255, 255], [255, 255, 0, 255], [255, 0, 0, 255], [0, 255, 0, 255],
                ]
                assert scene.read_bytes() == before_sampling
                argument_error = await client.call_tool("material_sample", {"samples": []})
                assert argument_error.is_error and argument_error.structured_content is None
                inspected = await client.call_tool("scene_inspect", {})
                assert not inspected.is_error
                revision = inspected.structured_content["revision"]
                arguments = {
                    "expected_revision": revision,
                    "commands": [{"operation": "set_door_duration", "id": "front_door", "duration_seconds": 3.0}],
                }
                schema = next(t.input_schema for t in listed.tools if t.name == "scene_apply")
                Draft202012Validator(schema).validate(arguments)
                changed = await client.call_tool("scene_apply", arguments)
                assert not changed.is_error
                assert changed.structured_content["revision"] == revision + 1
                stale = await client.call_tool("scene_apply", arguments)
                assert stale.is_error
                undone = await client.call_tool("scene_undo", {"expected_revision": revision + 1})
                assert not undone.is_error
                assert undone.structured_content["revision"] == revision + 2
                after = await client.call_tool("scene_inspect", {})
                assert after.structured_content["scene"]["doors"]["front_door"]["duration_seconds"] == 1.0
                asset = json.loads((Path(__file__).resolve().parents[1] / "tests/fixtures/triangle-asset.json").read_text())
                asset["material_slots"][0] = "door_material"
                mesh_arguments = {
                    "expected_revision": revision + 2,
                    "commands": [
                        {"operation": "set_mesh_asset", "id": "sdk_mesh", "asset": asset},
                        {"operation": "create_entity", "id": "sdk_mesh_entity", "entity": {
                            "name": "SDK mesh", "parent": None,
                            "transform": {"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]},
                            "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "sdk_mesh"}, "material": None},
                        }},
                    ],
                }
                Draft202012Validator(schema).validate(mesh_arguments)
                created = await client.call_tool("scene_apply", mesh_arguments)
                assert not created.is_error
                mesh_edit = {"expected_revision": revision + 3, "commands": [
                    {"operation": "set_mesh_vertices", "id": "sdk_mesh", "positions": {"a": [0, 0, 0.5]}}
                ]}
                Draft202012Validator(schema).validate(mesh_edit)
                edited = await client.call_tool("scene_apply", mesh_edit)
                assert not edited.is_error
                inspected_mesh = await client.call_tool("scene_inspect", {"mesh_asset": "sdk_mesh"})
                assert inspected_mesh.structured_content["mesh_asset"]["vertices"]["a"] == [0, 0, 0.5]
                deleted = await client.call_tool("scene_apply", {"expected_revision": revision + 4, "commands": [
                    {"operation": "delete_mesh_asset", "id": "sdk_mesh"}
                ]})
                assert deleted.is_error
                undone_mesh = await client.call_tool("scene_undo", {"expected_revision": revision + 4})
                assert not undone_mesh.is_error
                assert undone_mesh.structured_content["revision"] == revision + 5
                protocol = initialized.protocol_version
        loaded = json.loads(subprocess.check_output(
            [str(binary), "scene", "inspect", "--scene", str(scene)], text=True
        ))
        assert loaded["revision"] == revision + 5
        assert loaded["scene"]["mesh_assets"]["sdk_mesh"] == asset
        assert loaded["scene"]["doors"]["front_door"]["duration_seconds"] == 1.0
        print(json.dumps({
            "sdk_version": importlib.metadata.version("mcp"),
            "protocol_version": protocol,
            "initialize": "passed", "discovery": "passed", "input_schemas": "passed",
            "inspect": "passed", "apply": "passed", "stale_revision": "passed",
            "undo": "passed", "reload": "passed",
            "mesh_create_edit_query": "passed", "referenced_mesh_delete_rejected": "passed",
            "mesh_undo_reload": "passed", "product_milestone_acceptance": False,
            "model_package_schemas": "passed", "model_import_failure_receipt": "passed",
            "material_project_schemas": "passed", "material_four_quadrant_sampling": "passed",
            "material_argument_error_boundary": "passed",
        }))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    if sys.platform == "win32" and args.binary.suffix != ".exe":
        args.binary = args.binary.with_suffix(".exe")
    asyncio.run(run(args.binary.resolve()))
