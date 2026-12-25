//! Untrusted GLB input. Every case must end in a clear error, not a panic and
//! not an allocation sized by a number that the file only declares.
//! No test here needs a GPU.

use super::glb::{load_glb_bytes, load_glb_file};

use serde_json::{Value, json};

const JSON_CHUNK: u32 = 0x4E4F_534A;
const BIN_CHUNK: u32 = 0x004E_4942;

fn container(chunks: &[(u32, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (kind, data) in chunks {
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(&kind.to_le_bytes());
        body.extend_from_slice(data);
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(12 + body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn glb(gltf: &Value, bin: &[u8]) -> Vec<u8> {
    let mut text = serde_json::to_vec(gltf).unwrap();
    while text.len() % 4 != 0 {
        text.push(b' ');
    }
    let mut data = bin.to_vec();
    while data.len() % 4 != 0 {
        data.push(0);
    }
    container(&[(JSON_CHUNK, &text), (BIN_CHUNK, &data)])
}

fn floats(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// One triangle: three positions (36 bytes), then three u32 indices.
fn triangle() -> (Value, Vec<u8>) {
    let mut bin = floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
    bin.extend([0u32, 1, 2].iter().flat_map(|i| i.to_le_bytes()));
    let gltf = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "mesh": 0 }],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1 }] }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
            { "buffer": 0, "byteOffset": 36, "byteLength": 12 }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5125, "count": 3, "type": "SCALAR" }
        ],
        "buffers": [{ "byteLength": 48 }]
    });
    (gltf, bin)
}

fn expect_error(bytes: &[u8], needle: &str) {
    match load_glb_bytes(bytes) {
        Ok(_) => panic!("accepted, expected an error containing '{needle}'"),
        Err(e) => assert!(
            e.contains(needle),
            "error '{e}' does not contain '{needle}'"
        ),
    }
}

/// Apply one change to the valid triangle and expect an error.
fn reject(change: impl FnOnce(&mut Value), needle: &str) {
    let (mut gltf, bin) = triangle();
    change(&mut gltf);
    expect_error(&glb(&gltf, &bin), needle);
}

#[test]
fn the_unchanged_triangle_loads() {
    let (gltf, bin) = triangle();
    assert_eq!(load_glb_bytes(&glb(&gltf, &bin)).unwrap().triangle_count, 1);
}

#[test]
fn truncated_header_and_wrong_magic_or_version() {
    let (gltf, bin) = triangle();
    let good = glb(&gltf, &bin);
    for len in [0, 4, 11] {
        expect_error(&good[..len], "truncated");
    }
    let mut bad = good.clone();
    bad[0] = b'x';
    expect_error(&bad, "magic");
    let mut bad = good;
    bad[4] = 1;
    expect_error(&bad, "version");
}

#[test]
fn truncated_file_and_chunk_lengths_beyond_the_file() {
    let (gltf, bin) = triangle();
    let good = glb(&gltf, &bin);
    expect_error(&good[..good.len() - 4], "truncated");

    let mut bad = good.clone();
    bad[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    expect_error(&bad, "chunk");

    // Four stray bytes: too few for a chunk header.
    let mut bad = good;
    bad.extend_from_slice(&[0; 4]);
    let len = bad.len() as u32;
    bad[8..12].copy_from_slice(&len.to_le_bytes());
    expect_error(&bad, "chunk header");
}

#[test]
fn accessor_counts_and_offsets_stay_inside_the_buffer_view() {
    for count in [4, u64::MAX] {
        reject(|g| g["accessors"][0]["count"] = json!(count), "exceeds");
        reject(|g| g["accessors"][1]["count"] = json!(count), "exceeds");
    }
    reject(|g| g["accessors"][0]["byteOffset"] = json!(4), "exceeds");
    reject(
        |g| g["accessors"][0]["byteOffset"] = json!(u64::MAX),
        "exceeds",
    );
    reject(|g| g["accessors"][0]["count"] = json!(-1), "count");
    reject(
        |g| g["bufferViews"][0]["byteOffset"] = json!(u64::MAX),
        "BufferView",
    );
    reject(
        |g| g["bufferViews"][0]["byteLength"] = json!(49),
        "BufferView",
    );
    reject(
        |g| g["bufferViews"][0]["byteStride"] = json!(0),
        "byteStride",
    );
    reject(
        |g| g["bufferViews"][0]["byteStride"] = json!(u64::MAX),
        "exceeds",
    );
}

#[test]
fn unsupported_accessors_and_external_buffers() {
    reject(
        |g| g["accessors"][0]["sparse"] = json!({ "count": 1 }),
        "sparse",
    );
    reject(
        |g| {
            g["accessors"][0]
                .as_object_mut()
                .unwrap()
                .remove("bufferView");
        },
        "bufferView",
    );
    reject(
        |g| g["accessors"][0]["componentType"] = json!(1),
        "componentType",
    );
    reject(|g| g["accessors"][0]["type"] = json!("VEC2"), "VEC3");
    reject(
        |g| g["accessors"][1]["componentType"] = json!(5126),
        "index",
    );
    reject(|g| g["buffers"][0]["uri"] = json!("other.bin"), "external");
    reject(|g| g["bufferViews"][0]["buffer"] = json!(1), "external");
}

#[test]
fn indices_attributes_and_references_must_be_in_range() {
    reject(|g| g["accessors"][0]["count"] = json!(2), "vertex");
    reject(
        |g| g["meshes"][0]["primitives"][0]["attributes"]["NORMAL"] = json!(2),
        "Accessor",
    );
    reject(
        |g| {
            let short =
                json!({ "bufferView": 0, "componentType": 5126, "count": 2, "type": "VEC3" });
            g["accessors"].as_array_mut().unwrap().push(short);
            g["meshes"][0]["primitives"][0]["attributes"]["NORMAL"] = json!(2);
        },
        "NORMAL",
    );
    reject(
        |g| g["meshes"][0]["primitives"][0]["material"] = json!(7),
        "Material",
    );
    reject(|g| g["nodes"][0]["mesh"] = json!(7), "Mesh");
    reject(|g| g["scenes"][0]["nodes"] = json!([7]), "Node");
    reject(|g| g["nodes"][0]["children"] = json!([7]), "Node");
    reject(|g| g["scene"] = json!(7), "Scene");
}

#[test]
fn node_graph_must_be_a_forest() {
    reject(|g| g["nodes"][0]["children"] = json!([0]), "cycle");
    reject(
        |g| g["nodes"] = json!([{ "children": [1] }, { "children": [0], "mesh": 0 }]),
        "cycle",
    );
    reject(
        |g| g["nodes"] = json!([{ "children": [2] }, { "children": [2] }, { "mesh": 0 }]),
        "parent",
    );
    reject(
        |g| g["scenes"][0]["nodes"] = json!([0, 0]),
        "more than once",
    );
}

fn chain(length: usize) -> Value {
    let nodes: Vec<Value> = (0..length)
        .map(|i| {
            if i + 1 < length {
                json!({ "children": [i + 1] })
            } else {
                json!({ "mesh": 0 })
            }
        })
        .collect();
    json!(nodes)
}

#[test]
fn deep_node_graphs_are_limited() {
    let (mut gltf, bin) = triangle();
    gltf["nodes"] = chain(500);
    assert!(load_glb_bytes(&glb(&gltf, &bin)).is_ok());
    gltf["nodes"] = chain(200_000);
    expect_error(&glb(&gltf, &bin), "depth");
}

#[test]
fn non_finite_geometry_is_rejected() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let (gltf, mut bin) = triangle();
        bin[4..8].copy_from_slice(&bad.to_le_bytes());
        expect_error(&glb(&gltf, &bin), "finite");
    }
    let (mut gltf, mut bin) = triangle();
    bin.extend(floats(&[f32::NAN; 9]));
    gltf["bufferViews"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "buffer": 0, "byteOffset": 48, "byteLength": 36 }));
    gltf["accessors"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3" }));
    gltf["meshes"][0]["primitives"][0]["attributes"]["NORMAL"] = json!(2);
    expect_error(&glb(&gltf, &bin), "finite");

    reject(
        |g| g["nodes"][0]["scale"] = json!([1e300, 1.0, 1.0]),
        "finite",
    );
    reject(
        |g| g["nodes"][0]["rotation"] = json!([0, 0, 0, 0]),
        "finite",
    );
}

#[test]
fn instanced_geometry_is_limited_before_it_is_built() {
    // 1000 nodes that each draw 60 000 vertices: 60 million from 720 KB.
    let gltf = json!({
        "scenes": [{ "nodes": (0..1000).collect::<Vec<_>>() }],
        "nodes": vec![json!({ "mesh": 0 }); 1000],
        "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 } }] }],
        "bufferViews": [{ "buffer": 0, "byteLength": 720_000 }],
        "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 60_000, "type": "VEC3" }],
    });
    expect_error(&glb(&gltf, &vec![0; 720_000]), "vertex limit");

    let gltf = json!({
        "scenes": [{ "nodes": (0..2000).collect::<Vec<_>>() }],
        "nodes": vec![json!({ "mesh": 0 }); 2000],
        "meshes": [{ "primitives": vec![json!({ "mode": 1 }); 1000] }],
    });
    expect_error(&glb(&gltf, &[]), "primitive limit");
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// A PNG that only declares its size: header, a few bytes of pixel data, end.
fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [
        (b"IHDR", ihdr.as_slice()),
        (b"IDAT", &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]),
        (b"IEND", &[]),
    ] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    out
}

fn with_image(image: &[u8]) -> Vec<u8> {
    let (mut gltf, mut bin) = triangle();
    gltf["bufferViews"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "buffer": 0, "byteOffset": bin.len(), "byteLength": image.len() }));
    bin.extend_from_slice(image);
    gltf["images"] = json!([{ "bufferView": 2 }]);
    gltf["textures"] = json!([{ "source": 0 }]);
    gltf["materials"] = json!([{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]);
    gltf["meshes"][0]["primitives"][0]["material"] = json!(0);
    glb(&gltf, &bin)
}

#[test]
fn png_dimensions_are_checked_before_decoding() {
    expect_error(&with_image(&png_header(100_000, 100_000)), "16384");
    expect_error(&with_image(&png_header(16385, 1)), "16384");
    // Inside the dimension limit, but far more pixels than the data can hold.
    expect_error(&with_image(&png_header(16000, 16000)), "too short");
    expect_error(&with_image(b"\xFF\xD8\xFF\xE0 a JPEG"), "PNG");
}

#[test]
fn files_above_the_size_limit_are_not_read() {
    let dir = super::test_dir::TestDir::new("size-limit");
    let path = dir.path("huge.glb");
    // Sparse: the length is set, no data is written.
    std::fs::File::create(&path)
        .unwrap()
        .set_len(2 * 1024 * 1024 * 1024 + 1)
        .unwrap();
    let error = load_glb_file(&path).unwrap_err();
    assert!(error.contains("2 GiB"), "{error}");

    let error = load_glb_file(&dir.path(".")).unwrap_err();
    assert!(error.contains("not a regular file"), "{error}");
}

fn push_view(gltf: &mut Value, bin: &mut Vec<u8>, data: &[u8]) -> usize {
    while bin.len() % 4 != 0 {
        bin.push(0);
    }
    let views = gltf["bufferViews"].as_array_mut().unwrap();
    views.push(json!({ "buffer": 0, "byteOffset": bin.len(), "byteLength": data.len() }));
    bin.extend_from_slice(data);
    views.len() - 1
}

fn push_accessor(gltf: &mut Value, accessor: Value) -> usize {
    let accessors = gltf["accessors"].as_array_mut().unwrap();
    accessors.push(accessor);
    accessors.len() - 1
}

/// A unit quad in the glTF XY plane, facing glTF +Z. U grows with +X and V
/// grows with -Y.
fn quad() -> (Value, Vec<u8>) {
    let (mut gltf, _) = triangle();
    let mut bin = floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0]);
    bin.extend([0u32, 1, 2, 0, 2, 3].iter().flat_map(|i| i.to_le_bytes()));
    gltf["bufferViews"] = json!([
        { "buffer": 0, "byteOffset": 0, "byteLength": 48 },
        { "buffer": 0, "byteOffset": 48, "byteLength": 24 }
    ]);
    gltf["accessors"][0]["count"] = json!(4);
    gltf["accessors"][1]["count"] = json!(6);
    let uv = push_view(
        &mut gltf,
        &mut bin,
        &floats(&[0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0]),
    );
    let uv = push_accessor(
        &mut gltf,
        json!({ "bufferView": uv, "componentType": 5126, "count": 4, "type": "VEC2" }),
    );
    gltf["meshes"][0]["primitives"][0]["attributes"]["TEXCOORD_0"] = json!(uv);
    (gltf, bin)
}

fn close(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        assert!((a - e).abs() < 1e-5, "{actual:?} != {expected:?}");
    }
}

/// Every triangle winds counter-clockwise around its vertex normals, so back
/// face culling keeps the side that the normals describe.
fn assert_winding_matches_normals(primitive: &super::glb::PbrPrimitive) {
    for tri in primitive.indices.chunks_exact(3) {
        let [a, b, c] = [0, 1, 2].map(|k| primitive.vertices[tri[k] as usize]);
        let p = |v: super::glb::PbrVertex| glam::Vec3::from_array(v.position);
        let face = (p(b) - p(a)).cross(p(c) - p(a));
        assert!(face.dot(glam::Vec3::from_array(a.normal)) > 0.0);
    }
}

/// Position relative to the first vertex: independent of where the loader puts
/// its origin.
fn offset_from_first(primitive: &super::glb::PbrPrimitive, index: usize) -> [f32; 3] {
    std::array::from_fn(|k| {
        primitive.vertices[index].position[k] - primitive.vertices[0].position[k]
    })
}

#[test]
fn node_transforms_and_the_axis_change_reach_the_vertices() {
    let (mut gltf, bin) = quad();
    // Parent: move. Child: stretch X by 2, then turn 90 degrees about glTF Y.
    let half = std::f64::consts::FRAC_1_SQRT_2;
    gltf["nodes"] = json!([
        { "children": [1], "translation": [10, 20, 30] },
        { "mesh": 0, "scale": [2, 1, 1], "rotation": [0, half, 0, half] }
    ]);
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    let p = &scene.primitives[0];

    // glTF +X edge: stretched to 2, turned to glTF -Z, which is Formora +Y.
    close(&offset_from_first(p, 1), &[0.0, 2.0, 0.0]);
    // glTF +Y edge is Formora +Z.
    close(&offset_from_first(p, 3), &[0.0, 0.0, 1.0]);
    for v in &p.vertices {
        // glTF +Z, turned to glTF +X.
        close(&v.normal, &[1.0, 0.0, 0.0]);
        close(&v.tangent, &[0.0, 1.0, 0.0, 1.0]);
    }
    assert_winding_matches_normals(p);
}

#[test]
fn computed_normals_and_tangents_follow_the_surface_and_its_uvs() {
    let (gltf, bin) = quad();
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    let p = &scene.primitives[0];
    for v in &p.vertices {
        close(&v.normal, &[0.0, -1.0, 0.0]);
        close(&v.tangent, &[1.0, 0.0, 0.0, 1.0]);
    }
    assert_winding_matches_normals(p);
}

#[test]
fn a_mirrored_node_keeps_the_front_face_in_front() {
    for with_normals in [false, true] {
        let (mut gltf, mut bin) = quad();
        if with_normals {
            let view = push_view(&mut gltf, &mut bin, &floats(&[0.0, 0.0, 1.0].repeat(4)));
            let normal = push_accessor(
                &mut gltf,
                json!({ "bufferView": view, "componentType": 5126, "count": 4, "type": "VEC3" }),
            );
            gltf["meshes"][0]["primitives"][0]["attributes"]["NORMAL"] = json!(normal);
        }
        gltf["nodes"][0]["scale"] = json!([-1, 1, 1]);
        let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
        let p = &scene.primitives[0];
        close(&offset_from_first(p, 1), &[-1.0, 0.0, 0.0]);
        close(&p.vertices[0].normal, &[0.0, -1.0, 0.0]);
        assert_winding_matches_normals(p);
    }
}

#[test]
fn vertex_colors_reach_the_vertices() {
    let (mut gltf, mut bin) = quad();
    let view = push_view(
        &mut gltf,
        &mut bin,
        &[255, 0, 51, 0, 0, 255, 0, 0, 0, 0, 255, 0, 51, 51, 51, 0],
    );
    gltf["bufferViews"][view]["byteStride"] = json!(4);
    let color = push_accessor(
        &mut gltf,
        json!({ "bufferView": view, "componentType": 5121, "normalized": true,
                "count": 4, "type": "VEC3" }),
    );
    gltf["meshes"][0]["primitives"][0]["attributes"]["COLOR_0"] = json!(color);
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    let colors: Vec<_> = scene.primitives[0]
        .vertices
        .iter()
        .map(|v| v.color)
        .collect();
    close(&colors[0], &[1.0, 0.0, 0.2, 1.0]);
    close(&colors[1], &[0.0, 1.0, 0.0, 1.0]);
    close(&colors[3], &[0.2, 0.2, 0.2, 1.0]);
}

#[test]
fn geometry_far_from_the_origin_keeps_its_shape() {
    let (mut gltf, mut bin) = quad();
    bin[..48].copy_from_slice(&floats(&[
        0.0, 0.0, 0.0, 0.01, 0.0, 0.0, 0.01, 0.01, 0.0, 0.0, 0.01, 0.0,
    ]));
    gltf["nodes"][0]["translation"] = json!([4_000_000.3, 100_000.7, 500_000.1]);
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    let p = &scene.primitives[0];
    close(&offset_from_first(p, 1), &[0.01, 0.0, 0.0]);
    close(&offset_from_first(p, 3), &[0.0, 0.0, 0.01]);
    close(&p.vertices[0].normal, &[0.0, -1.0, 0.0]);
    assert_winding_matches_normals(p);
}

#[test]
fn a_required_extension_that_is_not_implemented_is_an_error() {
    for name in ["KHR_draco_mesh_compression", "EXT_something_unknown"] {
        // The extension is named even when the file then looks broken without it.
        reject(
            |g| {
                g["extensionsRequired"] = json!([name]);
                g["accessors"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("bufferView");
            },
            name,
        );
    }
    reject(
        |g| g["extensionsRequired"] = json!([1]),
        "extensionsRequired",
    );

    let (mut gltf, bin) = triangle();
    gltf["extensionsUsed"] = json!(["EXT_something_unknown"]);
    gltf["extensionsRequired"] = json!(["KHR_mesh_quantization"]);
    assert!(load_glb_bytes(&glb(&gltf, &bin)).is_ok());
}

#[test]
fn a_primitive_without_a_material_uses_the_default_material() {
    let (mut gltf, bin) = triangle();
    gltf["materials"] = json!([{
        "name": "other",
        "pbrMetallicRoughness": { "baseColorFactor": [1, 0, 0, 1] }
    }]);
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    let used = &scene.materials[scene.primitives[0].material_index];
    assert_eq!(used.name, "default");
    assert_eq!(used.base_color_factor, [1.0; 4]);

    // The added material is not one that the file can name.
    reject(
        |g| g["meshes"][0]["primitives"][0]["material"] = json!(0),
        "Material",
    );
}

fn tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 2, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[200; 16]).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn images_with_the_same_bytes_are_decoded_once() {
    let (mut gltf, mut bin) = triangle();
    let view = push_view(&mut gltf, &mut bin, &tiny_png());
    // A second view of the same bytes, and three images that use the two.
    let alias = gltf["bufferViews"][view].clone();
    gltf["bufferViews"].as_array_mut().unwrap().push(alias);
    gltf["images"] = json!([
        { "bufferView": view }, { "bufferView": view }, { "bufferView": view + 1 }
    ]);
    gltf["textures"] = json!([{ "source": 0 }, { "source": 1 }, { "source": 2 }]);
    gltf["materials"] = (0..3)
        .map(|i| json!({ "pbrMetallicRoughness": { "baseColorTexture": { "index": i } } }))
        .collect();
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    assert_eq!(scene.textures.len(), 1);
}

#[test]
fn decoded_textures_are_limited_to_two_gib() {
    assert_eq!(super::glb::MAX_TEXTURE_BYTES, 2 * 1024 * 1024 * 1024);
}

#[cfg(unix)]
#[test]
fn a_hard_link_to_the_input_is_the_same_file() {
    let dir = super::test_dir::TestDir::new("hard-link");
    let input = dir.path("in.glb");
    let link = dir.path("out.png");
    std::fs::write(&input, b"glTF").unwrap();
    std::fs::hard_link(&input, &link).unwrap();
    let error = super::validate_render_paths(&input, &link).unwrap_err();
    assert!(error.contains("same file"), "{error}");
}

#[cfg(unix)]
#[test]
fn an_output_that_is_not_a_regular_file_is_refused() {
    let dir = super::test_dir::TestDir::new("special-output");
    let input = dir.path("in.glb");
    std::fs::write(&input, b"glTF").unwrap();
    // The PNG is renamed over the output, which must not replace a device.
    for output in [std::path::PathBuf::from("/dev/null"), dir.path(".")] {
        let error = super::validate_render_paths(&input, &output).unwrap_err();
        assert!(error.contains("not a regular file"), "{error}");
    }
}

fn encode_png(color: png::ColorType, width: u32, height: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn header_length_below_twelve_and_extra_chunks_are_handled() {
    let mut short = b"glTF".to_vec();
    short.extend_from_slice(&2u32.to_le_bytes());
    short.extend_from_slice(&8u32.to_le_bytes());
    expect_error(&short, "Invalid GLB length header");

    let (gltf, bin) = triangle();
    let mut text = serde_json::to_vec(&gltf).unwrap();
    while text.len() % 4 != 0 {
        text.push(b' ');
    }
    let bytes = container(&[
        (JSON_CHUNK, &text),
        (0x1234_5678, &[0; 4]),
        (BIN_CHUNK, &bin),
    ]);
    assert_eq!(load_glb_bytes(&bytes).unwrap().triangle_count, 1);
}

#[test]
fn materials_alpha_modes_non_finite_factors_and_samplers() {
    let (mut gltf, mut bin) = triangle();
    let rgb = encode_png(png::ColorType::Rgb, 2, 2, &[12; 12]);
    let gray = encode_png(png::ColorType::Grayscale, 2, 2, &[200; 4]);
    let ga = encode_png(
        png::ColorType::GrayscaleAlpha,
        2,
        2,
        &[100, 255, 50, 128, 1, 255, 2, 0],
    );
    let v_rgb = push_view(&mut gltf, &mut bin, &rgb);
    let v_gray = push_view(&mut gltf, &mut bin, &gray);
    let v_ga = push_view(&mut gltf, &mut bin, &ga);
    gltf["images"] = json!([
        { "bufferView": v_rgb },
        { "bufferView": v_gray },
        { "bufferView": v_ga }
    ]);
    gltf["samplers"] = json!([
        { "wrapS": 33071, "wrapT": 33648, "magFilter": 9728 },
        { "wrapS": 10497, "wrapT": 10497, "magFilter": 9729 }
    ]);
    gltf["textures"] = json!([
        { "source": 0, "sampler": 0 },
        { "source": 1, "sampler": 1 },
        { "source": 2 },
        {}
    ]);
    gltf["materials"] = json!([
        {
            "name": "mask_ocean",
            "alphaMode": "MASK",
            "alphaCutoff": 0.4,
            "doubleSided": true,
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0 },
                "metallicRoughnessTexture": { "index": 1 }
            },
            "normalTexture": { "index": 2, "scale": 1.2 },
            "occlusionTexture": { "index": 3 }
        },
        {
            "name": "blend_mat",
            "alphaMode": "BLEND",
            "pbrMetallicRoughness": { "baseColorFactor": [1, 2] }
        }
    ]);
    gltf["meshes"][0]["primitives"][0]["material"] = json!(0);
    let scene = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    assert_eq!(scene.materials[0].alpha_mode, super::glb::AlphaMode::Mask);
    assert_eq!(scene.materials[1].alpha_mode, super::glb::AlphaMode::Blend);
    assert_eq!(scene.materials[1].base_color_factor, [1.0; 4]);
    assert!(scene.primitives[0].is_backdrop_like);
    assert_eq!(scene.core_bbox_min, scene.full_bbox_min);
    assert_eq!(scene.textures.len(), 3);
    assert!(scene.materials[0].occlusion_tex.is_none());

    // Non-finite material factor (overflows f32)
    reject(
        |g| {
            g["materials"] = json!([{
                "pbrMetallicRoughness": { "metallicFactor": 1e39 }
            }]);
        },
        "not finite",
    );

    // External image without bufferView
    reject(
        |g| {
            g["images"] = json!([{ "uri": "ext.png" }]);
            g["textures"] = json!([{ "source": 0 }]);
            g["materials"] =
                json!([{ "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }]);
        },
        "External/URI",
    );
}

#[test]
fn node_matrix_no_nodes_fallback_and_multi_primitive_mesh() {
    let (mut gltf, bin) = quad();
    // Node with explicit 4x4 matrix and scene without nodes list
    gltf["nodes"] = json!([{
        "mesh": 0,
        "matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 2,3,4,1]
    }]);
    gltf["scenes"] = json!([{}]);
    let s = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    assert!((s.origin[0] - 2.5).abs() < 1e-4);

    // No nodes referencing meshes -> fallback to meshes list
    let (mut gltf, bin) = quad();
    gltf["nodes"] = json!([]);
    gltf["scenes"] = json!([{}]);
    gltf["meshes"][0]["name"] = json!("fallback_mesh");
    let s = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    assert_eq!(s.primitives[0].name, "fallback_mesh");

    // Multi-primitive mesh + non-triangle mode
    let (mut gltf, bin) = triangle();
    let prim = gltf["meshes"][0]["primitives"][0].clone();
    gltf["meshes"][0]["primitives"] = json!([
        { "mode": 1 },
        prim.clone(),
        prim
    ]);
    let s = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    assert_eq!(s.primitives.len(), 2);
    assert!(s.primitives[0].name.contains('#'));

    // Missing attributes / missing POSITION are rejected clearly
    reject(
        |g| g["meshes"][0]["primitives"] = json!([{ "mode": 4 }]),
        "missing attributes",
    );
    reject(
        |g| g["meshes"][0]["primitives"] = json!([{ "mode": 4, "attributes": {} }]),
        "missing POSITION",
    );
}

#[test]
fn tangent_attribute_and_degenerate_normals_and_indices_variants() {
    let (mut gltf, mut bin) = quad();
    // Add zero normals, tangents (one valid, one degenerate) and scale X by -1
    let n_view = push_view(&mut gltf, &mut bin, &floats(&[0.0; 12]));
    let n_acc = push_accessor(
        &mut gltf,
        json!({ "bufferView": n_view, "componentType": 5126, "count": 4, "type": "VEC3" }),
    );
    let t_view = push_view(
        &mut gltf,
        &mut bin,
        &floats(&[
            1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0,
        ]),
    );
    let t_acc = push_accessor(
        &mut gltf,
        json!({ "bufferView": t_view, "componentType": 5126, "count": 4, "type": "VEC4" }),
    );
    let c_view = push_view(&mut gltf, &mut bin, &floats(&[1.0; 16]));
    let c_acc = push_accessor(
        &mut gltf,
        json!({ "bufferView": c_view, "componentType": 5126, "count": 4, "type": "VEC4" }),
    );
    gltf["meshes"][0]["primitives"][0]["attributes"]["NORMAL"] = json!(n_acc);
    gltf["meshes"][0]["primitives"][0]["attributes"]["TANGENT"] = json!(t_acc);
    gltf["meshes"][0]["primitives"][0]["attributes"]["COLOR_0"] = json!(c_acc);
    gltf["nodes"][0]["scale"] = json!([-1.0, 1.0, 1.0]);
    let s = load_glb_bytes(&glb(&gltf, &bin)).unwrap();
    assert_eq!(s.primitives[0].vertices[0].normal, [0.0, 0.0, 1.0]);
    assert_eq!(s.primitives[0].vertices[0].tangent[3], -1.0);

    // u8 and u16 indices + < 3 indices + empty primitive
    let (mut gltf, mut bin) = triangle();
    let i8_view = push_view(&mut gltf, &mut bin, &[0u8, 1, 2]);
    let i8_acc = push_accessor(
        &mut gltf,
        json!({ "bufferView": i8_view, "componentType": 5121, "count": 3, "type": "SCALAR" }),
    );
    gltf["meshes"][0]["primitives"][0]["indices"] = json!(i8_acc);
    assert_eq!(load_glb_bytes(&glb(&gltf, &bin)).unwrap().triangle_count, 1);

    let i16_view = push_view(&mut gltf, &mut bin, &[0, 0, 1, 0, 2, 0]);
    let i16_acc = push_accessor(
        &mut gltf,
        json!({ "bufferView": i16_view, "componentType": 5123, "count": 3, "type": "SCALAR" }),
    );
    gltf["meshes"][0]["primitives"][0]["indices"] = json!(i16_acc);
    assert_eq!(load_glb_bytes(&glb(&gltf, &bin)).unwrap().triangle_count, 1);

    // Non-scalar index accessor rejected
    let v_bad = push_view(&mut gltf, &mut bin, &[0u8; 24]);
    let a_bad = push_accessor(
        &mut gltf,
        json!({ "bufferView": v_bad, "componentType": 5123, "count": 3, "type": "VEC2" }),
    );
    gltf["meshes"][0]["primitives"][0]["indices"] = json!(a_bad);
    expect_error(&glb(&gltf, &bin), "SCALAR");

    // Empty primitive and < 3 indices -> no renderable triangle primitives
    let (mut gltf, bin) = triangle();
    gltf["accessors"][0]["count"] = json!(0);
    gltf["accessors"][1]["count"] = json!(0);
    expect_error(&glb(&gltf, &bin), "no renderable triangle");

    let (mut gltf, bin) = triangle();
    gltf["accessors"][1]["count"] = json!(2);
    expect_error(&glb(&gltf, &bin), "no renderable triangle");
}
