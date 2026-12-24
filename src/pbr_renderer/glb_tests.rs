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
