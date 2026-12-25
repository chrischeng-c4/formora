#!/usr/bin/env python3
"""Check the built server with the official Python MCP client (mcp==2.3.0)."""
import argparse
import asyncio
import base64
import importlib.metadata
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from jsonschema import Draft202012Validator

EXPECTED_TOOLS = [
    "ops_search",
    "ops_describe",
    "ops_run",
    "ops_batch",
    "project_query",
    "render",
]


async def run(binary):
    with tempfile.TemporaryDirectory(prefix="formora-sdk-test-") as directory:
        project = Path(directory) / "room.formora"
        subprocess.run(
            [str(binary), "project", "init", "--project", str(project)],
            check=True,
            capture_output=True,
            text=True,
        )
        parameters = StdioServerParameters(
            command=str(binary), args=["mcp", "--project", str(project)]
        )
        async with stdio_client(parameters) as (reader, writer):
            async with ClientSession(reader, writer, read_timeout_seconds=15) as client:
                initialized = await client.initialize()
                listed = await client.list_tools()
                names = [t.name for t in listed.tools]
                assert names == EXPECTED_TOOLS, f"expected {EXPECTED_TOOLS}, got {names}"
                payload = json.dumps(
                    {
                        "tools": [
                            {
                                "name": t.name,
                                "description": t.description,
                                "inputSchema": t.input_schema,
                            }
                            for t in listed.tools
                        ]
                    }
                )
                assert len(payload.encode("utf-8")) < 16 * 1024
                for tool in listed.tools:
                    Draft202012Validator.check_schema(tool.input_schema)

                # ops_search("parent") finds scene.reparent.
                searched = await client.call_tool("ops_search", {"search": "parent"})
                assert not searched.is_error
                ops = searched.structured_content["result"]["operations"]
                assert any(op["name"] == "scene.reparent" for op in ops)

                # ops_describe returns valid schema.
                described = await client.call_tool("ops_describe", {"name": "scene.create"})
                assert not described.is_error
                Draft202012Validator.check_schema(described.structured_content["result"]["input"])

                # Unknown operation returns is_error=True with op.not_found.
                missing_op = await client.call_tool(
                    "ops_run", {"operation": "no.such_op", "input": {}}
                )
                assert missing_op.is_error
                assert missing_op.structured_content["ok"] is False
                assert missing_op.structured_content["error"]["code"] == "op.not_found"

                # ops_batch creates entities with $ref.
                batch = await client.call_tool(
                    "ops_batch",
                    {
                        "operations": [
                            {
                                "operation": "scene.create",
                                "input": {
                                    "id": "floor",
                                    "kind": "cube",
                                    "size": [4, 3, 0.1],
                                    "translation": [0, 0, -0.05],
                                },
                            },
                            {
                                "operation": "scene.create",
                                "input": {
                                    "id": "box",
                                    "kind": "cube",
                                    "size": [1, 1, 1],
                                    "translation": [0, 0, 0.5],
                                },
                            },
                            {
                                "operation": "annotation.add",
                                "input": {
                                    "text": "check floor",
                                    "entity": {"$ref": "/results/0/id"},
                                },
                            },
                        ]
                    },
                )
                assert not batch.is_error
                assert batch.structured_content["revision"] == 1

                # Concurrent CLI edit is visible in the very next project_query.
                subprocess.run(
                    [
                        str(binary),
                        "scene",
                        "create",
                        "--project",
                        str(project),
                        "--id",
                        "cli_cube",
                        "--kind",
                        "cube",
                        "--translation",
                        "2,0,0.5",
                    ],
                    check=True,
                    capture_output=True,
                    text=True,
                )
                queried = await client.call_tool("project_query", {})
                assert not queried.is_error
                assert queried.structured_content["revision"] == 2
                ids = [item["id"] for item in queried.structured_content["result"]["items"]]
                assert ids == ["box", "cli_cube", "floor"]

                # dry_run leaves revision unchanged; stale expect_revision fails.
                dry = await client.call_tool(
                    "ops_run",
                    {
                        "operation": "scene.delete",
                        "input": {"id": "cli_cube"},
                        "dry_run": True,
                        "expect_revision": 2,
                    },
                )
                assert not dry.is_error
                assert dry.structured_content["dry_run"] is True
                assert dry.structured_content["revision"] == 2
                stale = await client.call_tool(
                    "ops_run",
                    {
                        "operation": "scene.delete",
                        "input": {"id": "cli_cube"},
                        "expect_revision": 1,
                    },
                )
                assert stale.is_error
                assert stale.structured_content["error"]["code"] == "revision.conflict"

                # render returns base64 PNG matching CLI render contact-sheet bit-for-bit.
                cli_png = Path(directory) / "cli.png"
                subprocess.run(
                    [
                        str(binary),
                        "render",
                        "contact-sheet",
                        "--project",
                        str(project),
                        "--views",
                        "front,right,top,iso",
                        "--cell-size",
                        "256",
                        "--engine",
                        "cpu",
                        "--output",
                        str(cli_png),
                    ],
                    check=True,
                    capture_output=True,
                    text=True,
                )
                rendered = await client.call_tool(
                    "render",
                    {
                        "views": ["front", "right", "top", "iso"],
                        "cell_size": 256,
                        "engine": "cpu",
                    },
                )
                assert not rendered.is_error
                assert rendered.structured_content["result"]["width"] == 512
                assert rendered.structured_content["result"]["height"] == 512
                assert rendered.structured_content["result"]["engine"] == "cpu"
                image_blocks = [b for b in rendered.content if b.type == "image"]
                assert len(image_blocks) == 1
                assert image_blocks[0].mime_type == "image/png"
                assert base64.b64decode(image_blocks[0].data) == cli_png.read_bytes()

                # history.undo works via ops_run.
                undone = await client.call_tool(
                    "ops_run", {"operation": "history.undo", "input": {}}
                )
                assert not undone.is_error
                assert undone.structured_content["revision"] == 3
                protocol = initialized.protocol_version

        print(
            json.dumps(
                {
                    "sdk_version": importlib.metadata.version("mcp"),
                    "protocol_version": protocol,
                    "initialize": "passed",
                    "six_fixed_tools": "passed",
                    "tools_list_under_16kib": "passed",
                    "input_schemas": "passed",
                    "ops_search_parent": "passed",
                    "ops_describe": "passed",
                    "unknown_op_error": "passed",
                    "ops_batch": "passed",
                    "concurrent_cli_edit_visible": "passed",
                    "dry_run_and_stale_revision": "passed",
                    "render_bit_identical_png": "passed",
                    "undo": "passed",
                    "product_milestone_acceptance": False,
                }
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    if sys.platform == "win32" and args.binary.suffix != ".exe":
        args.binary = args.binary.with_suffix(".exe")
    asyncio.run(run(args.binary.resolve()))
