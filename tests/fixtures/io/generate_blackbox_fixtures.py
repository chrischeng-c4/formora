# SPDX-License-Identifier: MIT
# Clean-room black-box fixture generator for Formora #197 (FBX & Alembic).
# Invoked via:
#   /opt/homebrew/bin/blender --background --factory-startup --python tests/fixtures/io/generate_blackbox_fixtures.py
#
# Records only public Blender operator outputs as black-box test fixtures along with
# JSON expectations (vertex count, face count, generator script, and Blender version).

import json
import os
import bpy

SCRIPT_REL = "tests/fixtures/io/generate_blackbox_fixtures.py"
REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
FBX_DIR = os.path.join(REPO_ROOT, "tests", "fixtures", "fbx")
ABC_DIR = os.path.join(REPO_ROOT, "tests", "fixtures", "alembic")


def blender_version_str():
    return bpy.app.version_string


def reset_scene():
    bpy.ops.wm.read_factory_settings(use_empty=True)


def add_simple_cube(name="BlackboxCube", size=2.0):
    bpy.ops.mesh.primitive_cube_add(size=size, location=(0.0, 0.0, 0.0))
    obj = bpy.context.active_object
    obj.name = name
    obj.data.name = name + "Mesh"
    return obj


def write_expected(path, payload):
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(payload, fh, indent=2, sort_keys=True)
        fh.write("\n")


def main():
    os.makedirs(FBX_DIR, exist_ok=True)
    os.makedirs(ABC_DIR, exist_ok=True)
    version = blender_version_str()

    # 1. Black-box binary FBX cube fixture.
    reset_scene()
    obj = add_simple_cube(name="BlackboxCube", size=2.0)
    mesh = obj.data
    vert_count = len(mesh.vertices)
    face_count = len(mesh.polygons)

    fbx_path = os.path.join(FBX_DIR, "blender_cube.fbx")
    bpy.ops.export_scene.fbx(
        filepath=fbx_path,
        use_selection=False,
        object_types={"MESH"},
        add_leaf_bones=False,
        bake_anim=False,
    )
    write_expected(
        os.path.join(FBX_DIR, "blender_cube.expected.json"),
        {
            "format": "fbx",
            "fixture": "tests/fixtures/fbx/blender_cube.fbx",
            "generator_script": SCRIPT_REL,
            "generator_version": f"Blender {version}",
            "vertex_count": vert_count,
            "face_count": face_count,
            "mesh_count": 1,
            "byte_size": os.path.getsize(fbx_path),
        },
    )

    # 2. Black-box Ogawa Alembic cube fixture (2 frames so TimeSampling is present).
    reset_scene()
    obj = add_simple_cube(name="BlackboxAbcCube", size=2.0)
    mesh = obj.data
    vert_count = len(mesh.vertices)
    face_count = len(mesh.polygons)
    bpy.context.scene.frame_start = 1
    bpy.context.scene.frame_end = 2
    bpy.context.scene.render.fps = 24

    abc_path = os.path.join(ABC_DIR, "blender_cube.abc")
    bpy.ops.wm.alembic_export(
        filepath=abc_path,
        start=1,
        end=2,
        selected=False,
        uvs=True,
        normals=True,
        triangulate=False,
    )
    write_expected(
        os.path.join(ABC_DIR, "blender_cube.expected.json"),
        {
            "format": "alembic",
            "fixture": "tests/fixtures/alembic/blender_cube.abc",
            "generator_script": SCRIPT_REL,
            "generator_version": f"Blender {version}",
            "vertex_count": vert_count,
            "face_count": face_count,
            "mesh_count": 1,
            "frame_count": 2,
            "byte_size": os.path.getsize(abc_path),
        },
    )

    print(f"Generated FBX ({os.path.getsize(fbx_path)} bytes) and ABC ({os.path.getsize(abc_path)} bytes) with Blender {version}")


if __name__ == "__main__":
    main()
