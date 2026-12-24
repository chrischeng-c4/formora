//! `usd export` through the library, the CLI and MCP. The profile is `docs/usd-export.md`.
//!
//! The reader below understands only what the profile writes. It is independent of the
//! writer, so that counts, matrices and bindings are checked on the text itself.
use formora::mesh::MeshAsset;
use formora::scene::{
    Annotation, Door, Entity, EntityKind, Geometry, Material, Scene, Transform, room_demo,
};
use formora::usd::{MAX_OUTPUT_BYTES, document};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

// ---- reader ----

#[derive(Debug, Clone, PartialEq)]
enum Item {
    Number(f64),
    Text(String),
    Path(String),
    List(Vec<Item>),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(String),
    Text(String),
    Path(String),
    Mark(char),
}

#[derive(Debug, Default, PartialEq)]
struct Attribute {
    kind: String,
    value: Option<Item>,
    metadata: BTreeMap<String, Item>,
}

#[derive(Debug, Default, PartialEq)]
struct Prim {
    kind: String,
    name: String,
    metadata: BTreeMap<String, Item>,
    attributes: BTreeMap<String, Attribute>,
    children: Vec<Prim>,
}

fn tokens(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' => while chars.next_if(|c| *c != '\n').is_some() {},
            '"' => {
                let mut value = String::new();
                loop {
                    match chars.next().expect("string ends") {
                        '"' => break,
                        '\n' | '\r' => panic!("raw line break in a string"),
                        '\\' => value.push(match chars.next().expect("escape") {
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            'x' => {
                                let hex: String = chars.by_ref().take(2).collect();
                                char::from(u8::from_str_radix(&hex, 16).expect("two hex digits"))
                            }
                            other @ ('"' | '\\') => other,
                            other => panic!("unknown escape \\{other}"),
                        }),
                        other => value.push(other),
                    }
                }
                tokens.push(Token::Text(value));
            }
            '<' => tokens.push(Token::Path(
                chars.by_ref().take_while(|c| *c != '>').collect(),
            )),
            '(' | ')' | '[' | ']' | '{' | '}' | '=' | ',' => tokens.push(Token::Mark(c)),
            c if c.is_whitespace() => {}
            c => {
                let word = |c: &char| c.is_ascii_alphanumeric() || "_:.+-".contains(*c);
                assert!(word(&c), "unexpected character {c:?}");
                let mut value = c.to_string();
                while let Some(c) = chars.next_if(word) {
                    value.push(c);
                }
                tokens.push(Token::Word(value));
            }
        }
    }
    tokens
}

struct Reader {
    tokens: Vec<Token>,
    at: usize,
}

impl Reader {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Token {
        let token = self.tokens.get(self.at).expect("more input").clone();
        self.at += 1;
        token
    }

    fn take(&mut self, mark: char) -> bool {
        let found = self.peek() == Some(&Token::Mark(mark));
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, mark: char) {
        let token = self.next();
        assert_eq!(token, Token::Mark(mark), "at token {}", self.at);
    }

    fn word(&mut self) -> String {
        match self.next() {
            Token::Word(word) => word,
            other => panic!("expected a word, found {other:?}"),
        }
    }

    fn text(&mut self) -> String {
        match self.next() {
            Token::Text(text) => text,
            other => panic!("expected a string, found {other:?}"),
        }
    }

    fn value(&mut self) -> Item {
        match self.next() {
            Token::Text(text) => Item::Text(text),
            Token::Path(path) => Item::Path(path),
            Token::Word(word) => {
                let number: f64 = word.parse().expect("a number");
                assert!(number.is_finite(), "number {word}");
                Item::Number(number)
            }
            Token::Mark(open @ ('(' | '[')) => {
                let close = if open == '(' { ')' } else { ']' };
                let mut items = Vec::new();
                while !self.take(close) {
                    items.push(self.value());
                    self.take(',');
                }
                Item::List(items)
            }
            other => panic!("expected a value, found {other:?}"),
        }
    }

    fn metadata(&mut self) -> BTreeMap<String, Item> {
        let mut entries = BTreeMap::new();
        if self.take('(') {
            while !self.take(')') {
                let mut key = self.word();
                if key == "prepend" {
                    key = self.word();
                }
                self.expect('=');
                let value = self.value();
                assert!(entries.insert(key, value).is_none(), "repeated metadata");
            }
        }
        entries
    }

    fn prim(&mut self) -> Prim {
        let mut prim = Prim {
            kind: self.word(),
            name: self.text(),
            metadata: self.metadata(),
            ..Prim::default()
        };
        self.expect('{');
        while !self.take('}') {
            let mut word = self.word();
            if word == "def" {
                let child = self.prim();
                assert!(
                    prim.children.iter().all(|c| c.name != child.name),
                    "repeated prim {}",
                    child.name
                );
                prim.children.push(child);
                continue;
            }
            while word == "custom" || word == "uniform" {
                word = self.word();
            }
            let mut attribute = Attribute {
                kind: word,
                ..Attribute::default()
            };
            if self.take('[') {
                self.expect(']');
                attribute.kind.push_str("[]");
            }
            let name = self.word();
            if self.take('=') {
                attribute.value = Some(self.value());
            }
            attribute.metadata = self.metadata();
            assert!(
                prim.attributes.insert(name.clone(), attribute).is_none(),
                "repeated attribute {name}"
            );
        }
        prim
    }
}

/// The stage as a prim without a name. Its metadata is the stage metadata.
fn parse(text: &str) -> Prim {
    assert!(text.starts_with("#usda 1.0\n"));
    let mut reader = Reader {
        tokens: tokens(text),
        at: 0,
    };
    let mut stage = Prim {
        metadata: reader.metadata(),
        ..Prim::default()
    };
    while reader.peek().is_some() {
        assert_eq!(reader.word(), "def");
        stage.children.push(reader.prim());
    }
    stage
}

fn numbers(item: &Item, output: &mut Vec<f64>) {
    match item {
        Item::Number(n) => output.push(*n),
        Item::List(items) => items.iter().for_each(|item| numbers(item, output)),
        other => panic!("not numbers: {other:?}"),
    }
}

impl Prim {
    fn at(&self, path: &str) -> &Prim {
        path.split('/').fold(self, |prim, name| {
            prim.children
                .iter()
                .find(|c| c.name == name)
                .unwrap_or_else(|| panic!("no prim {name} of {path} in {:?}", prim.names()))
        })
    }

    fn names(&self) -> Vec<&str> {
        self.children.iter().map(|c| c.name.as_str()).collect()
    }

    fn value(&self, name: &str) -> &Item {
        self.attributes
            .get(name)
            .unwrap_or_else(|| panic!("{} has no {name}", self.name))
            .value
            .as_ref()
            .expect("a value")
    }

    fn numbers(&self, name: &str) -> Vec<f64> {
        let mut output = Vec::new();
        numbers(self.value(name), &mut output);
        output
    }

    fn integers(&self, name: &str) -> Vec<i64> {
        self.numbers(name).into_iter().map(|n| n as i64).collect()
    }

    fn text(&self, name: &str) -> &str {
        match self.value(name) {
            Item::Text(text) => text,
            other => panic!("{name} is {other:?}"),
        }
    }

    fn binding(&self) -> Option<&str> {
        self.attributes
            .get("material:binding")
            .map(|a| match &a.value {
                Some(Item::Path(path)) => path.as_str(),
                other => panic!("binding is {other:?}"),
            })
    }

    /// A `float` attribute, compared after the rounding that the schema requires.
    fn floats(&self, name: &str, expected: &[f64]) {
        let actual: Vec<_> = self.numbers(name).iter().map(|n| *n as f32).collect();
        let expected: Vec<_> = expected.iter().map(|n| *n as f32).collect();
        assert_eq!(actual, expected, "{name} of {}", self.name);
    }

    fn near(&self, name: &str, expected: &[f64]) {
        let actual = self.numbers(name);
        assert_eq!(actual.len(), expected.len(), "{name}: {actual:?}");
        for (a, e) in actual.iter().zip(expected) {
            assert!((a - e).abs() <= 1e-6, "{name}: {actual:?} != {expected:?}");
        }
    }

    fn faces_varying(&self, name: &str) {
        assert_eq!(
            self.attributes[name].metadata["interpolation"],
            Item::Text("faceVarying".into()),
            "{name}"
        );
    }

    fn assert_sorted(&self) {
        let names = self.names();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "children of {}", self.name);
        self.children.iter().for_each(Prim::assert_sorted);
    }
}

// ---- scenes ----

fn entity(parent: Option<&str>, translation: [f64; 3], content: EntityKind) -> Entity {
    Entity {
        name: "Entity".into(),
        parent: parent.map(str::to_owned),
        transform: Transform {
            translation,
            ..Transform::default()
        },
        content,
    }
}

fn mesh_entity(geometry: Geometry, material: Option<&str>) -> Entity {
    entity(
        None,
        [0.; 3],
        EntityKind::Mesh {
            geometry,
            material: material.map(str::to_owned),
        },
    )
}

fn asset_entity(asset: &str, material: Option<&str>) -> Entity {
    mesh_entity(Geometry::Asset { id: asset.into() }, material)
}

fn material(base_color: [f64; 4]) -> Material {
    Material {
        base_color,
        roughness: 0.25,
        metallic: 0.75,
    }
}

/// An asset with an edge for every polygon side, as validation requires.
fn asset(mut value: Value) -> MeshAsset {
    let mut edges = BTreeMap::new();
    if let Some(polygons) = value["polygons"].as_object() {
        for polygon in polygons.values() {
            let vertices = polygon["vertices"].as_array().unwrap();
            for (i, a) in vertices.iter().enumerate() {
                let mut side = [
                    a.as_str().unwrap(),
                    vertices[(i + 1) % vertices.len()].as_str().unwrap(),
                ];
                side.sort_unstable();
                let next = format!("side{:02}", edges.len());
                edges.entry(side.map(str::to_owned)).or_insert(next);
            }
        }
    }
    if value.get("edges").is_none() {
        value["edges"] = Value::Object(edges.into_iter().map(|(v, id)| (id, json!(v))).collect());
    }
    for (key, empty) in [("triangles", json!({})), ("material_slots", json!([]))] {
        if value.get(key).is_none() {
            value[key] = empty;
        }
    }
    serde_json::from_value(value).unwrap()
}

fn polygon(vertices: &[&str]) -> Value {
    json!({"vertices":vertices,"uv_layers":{},"corner_normals":null,"normal":null,
           "smooth":false,"material_slot":null})
}

fn triangle(vertices: [&str; 3]) -> Value {
    json!({"vertices":vertices,"uv_layers":{},"corner_normals":null,"material_slot":null})
}

/// A concave L in the XY plane, counterclockwise, and one triangle on three of its points.
fn l_shape() -> Value {
    json!({
        "vertices":{"v0":[0,0,0],"v1":[2,0,0],"v2":[2,1,0],"v3":[1,1,0],"v4":[1,2,0],"v5":[0,2,0]},
        "polygons":{"l":polygon(&["v0","v1","v2","v3","v4","v5"])},
        "triangles":{"t":triangle(["v5","v3","v1"])}
    })
}

fn one_asset(value: Value, materials: &[(&str, [f64; 4])], entity_material: Option<&str>) -> Scene {
    let mut scene = Scene::default();
    for (id, color) in materials {
        scene.materials.insert((*id).into(), material(*color));
    }
    scene
        .mesh_assets
        .insert("shape".into(), asset(value).into());
    scene
        .entities
        .insert("object".into(), asset_entity("shape", entity_material));
    scene
}

fn export(scene: &Scene) -> (String, Prim) {
    let document = document(scene, None, MAX_OUTPUT_BYTES).unwrap();
    let stage = parse(&document.text);
    (document.text, stage)
}

fn geometry(scene: &Scene) -> Prim {
    let (_, mut stage) = export(scene);
    let root = &mut stage.children[0];
    let object = root
        .children
        .iter_mut()
        .find(|c| c.name == "object")
        .unwrap();
    object.children.remove(0)
}

fn ids(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| (*v).to_owned()).collect()
}

/// A parent that is scaled and turned a quarter about Z, with one child.
fn hierarchy() -> Scene {
    let mut scene = Scene::default();
    scene
        .materials
        .insert("red".into(), material([1., 0., 0., 1.]));
    scene
        .materials
        .insert("spare".into(), material([0., 1., 0., 1.]));
    let mut parent = entity(None, [1., 2., 3.], EntityKind::Empty);
    parent.transform.scale = [2., 1., 1.];
    parent.transform.rotation = [
        0.,
        0.,
        std::f64::consts::FRAC_1_SQRT_2,
        std::f64::consts::FRAC_1_SQRT_2,
    ]
    .into();
    scene.entities.insert("parent".into(), parent);
    let mut child = mesh_entity(Geometry::Cube { size: [1.; 3] }, Some("red"));
    child.parent = Some("parent".into());
    child.transform.translation = [1., 0., 0.];
    scene.entities.insert("child".into(), child);
    let mut grandchild = entity(Some("child"), [0., 0., 5.], EntityKind::Empty);
    grandchild.name = "Deep".into();
    scene.entities.insert("grandchild".into(), grandchild);
    scene
        .entities
        .insert("other".into(), entity(None, [0.; 3], EntityKind::Empty));
    scene
}

// ---- files and processes ----

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-usd-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn with(scene: &Scene) -> Self {
        let project = Self::new();
        scene.save(&project.path("scene.json")).unwrap();
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort_unstable();
        names
    }

    fn run(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that refuses its arguments can exit before it reads.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn export(&self, scene: &str, output: &str, more: &[&str]) -> Output {
        let mut args = vec!["usd", "export", "--scene", scene, "--output", output];
        args.extend(more);
        self.run(&args, "")
    }

    /// The result document of an export that succeeds.
    fn exported(&self, output: &str, more: &[&str]) -> Value {
        document_of(&self.export("scene.json", output, more), 0)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn document_of(output: &Output, exit: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("standard output is one JSON document")
}

fn assert_error(value: &Value, code: &str, path: &str) {
    assert_eq!(value["ok"], false, "{value}");
    assert_eq!(value["operation"], "usd.export");
    assert_eq!(value["error"]["code"], code, "{value}");
    assert_eq!(value["error"]["path"], path, "{value}");
    for field in ["message", "hint"] {
        assert!(
            !value["error"][field].as_str().unwrap().is_empty(),
            "{value}"
        );
    }
}

fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn warned(warnings: &[formora::usd::Warning]) -> Vec<(Option<&str>, &str, &str)> {
    warnings
        .iter()
        .map(|w| {
            assert!(!w.message.is_empty());
            (w.id.as_deref(), w.field, w.code)
        })
        .collect()
}

// ---- the documented example ----

fn block(language: &str, containing: &str) -> String {
    include_str!("../../../docs/usd-export.md")
        .split(&format!("```{language}\n"))
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap())
        .find(|block| block.contains(containing))
        .unwrap()
        .to_owned()
}

#[test]
fn the_documented_example_is_the_output() {
    let project = Project::new();
    let scene = block("json", "schema_version");
    fs::write(project.path("scene.json"), &scene).unwrap();
    let value = project.exported("table.usda", &[]);
    assert_eq!(
        parse(&project.read("table.usda")),
        parse(&block("usda", "#usda"))
    );
    let bytes = fs::read(project.path("table.usda")).unwrap();
    assert_eq!(
        value,
        json!({"ok":true,"operation":"usd.export","revision":0,"changes":{},"warnings":[],
            "result":{"output":"table.usda","bytes":bytes.len(),"sha256":hex(&bytes),
                "entities":2,"meshes":1,"points":8,"faces":6,"materials":1,"cameras":0,"lights":0}})
    );
    assert_eq!(project.read("scene.json"), scene, "the source is unchanged");
    assert_eq!(project.files(), ["scene.json", "table.usda"]);
}

// ---- structure ----

#[test]
fn repeated_exports_are_byte_identical_sorted_and_in_metres_z_up() {
    let mut scene = room_demo().unwrap();
    scene.revision = 7;
    let project = Project::with(&scene);
    assert_eq!(project.exported("a.usda", &[])["revision"], 7);
    project.exported("b.usda", &[]);
    let text = project.read("a.usda");
    assert_eq!(text, project.read("b.usda"));
    assert_eq!(text, document(&scene, None, MAX_OUTPUT_BYTES).unwrap().text);
    assert!(text.ends_with('\n') && !text.contains('\r'));
    let stage = parse(&text);
    assert_eq!(stage.metadata["defaultPrim"], Item::Text("Formora".into()));
    assert_eq!(stage.metadata["metersPerUnit"], Item::Number(1.));
    assert_eq!(stage.metadata["upAxis"], Item::Text("Z".into()));
    assert_eq!(stage.names(), ["Formora"]);
    stage.assert_sorted();
}

#[test]
fn the_hierarchy_has_row_vector_local_matrices() {
    let (_, stage) = export(&hierarchy());
    let root = stage.at("Formora");
    assert_eq!(root.names(), ["Materials", "other", "parent"]);
    let parent = root.at("parent");
    assert_eq!(parent.kind, "Xform");
    // Scale 2 along X, then a quarter turn about Z, then the translation.
    #[rustfmt::skip]
    parent.near("xformOp:transform", &[
        0., 2., 0., 0.,
        -1., 0., 0., 0.,
        0., 0., 1., 0.,
        1., 2., 3., 1.,
    ]);
    assert_eq!(
        parent.value("xformOpOrder"),
        &Item::List(vec![Item::Text("xformOp:transform".into())])
    );
    #[rustfmt::skip]
    parent.at("child").near("xformOp:transform", &[
        1., 0., 0., 0.,
        0., 1., 0., 0.,
        0., 0., 1., 0.,
        1., 0., 0., 1.,
    ]);
    assert_eq!(parent.at("child").names(), ["Geometry", "grandchild"]);
    let grandchild = parent.at("child/grandchild");
    assert_eq!(grandchild.text("formora:id"), "grandchild");
    assert_eq!(grandchild.text("formora:name"), "Deep");
}

#[test]
fn a_parent_inverse_is_part_of_the_local_matrix() {
    let mut scene = hierarchy();
    scene.object_context = Some(json!({"states":{"child":{"parent_inverse":
        [[1,0,0,0],[0,1,0,0],[0,0,1,10],[0,0,0,1]]}}}));
    let (_, stage) = export(&scene);
    #[rustfmt::skip]
    stage.at("Formora/parent/child").near("xformOp:transform", &[
        1., 0., 0., 0.,
        0., 1., 0., 0.,
        0., 0., 1., 0.,
        1., 0., 10., 1.,
    ]);
    assert!(
        document(&scene, None, MAX_OUTPUT_BYTES)
            .unwrap()
            .warnings
            .is_empty()
    );
}

#[test]
fn ids_place_entities_in_world_space_with_their_descendants() {
    let scene = hierarchy();
    let selected = document(&scene, Some(&ids(&["child"])), MAX_OUTPUT_BYTES).unwrap();
    let stage = parse(&selected.text);
    let root = stage.at("Formora");
    assert_eq!(root.names(), ["Materials", "child"]);
    // The child is at parent * (1, 0, 0) = (1, 4, 3).
    #[rustfmt::skip]
    root.at("child").near("xformOp:transform", &[
        0., 2., 0., 0.,
        -1., 0., 0., 0.,
        0., 0., 1., 0.,
        1., 4., 3., 1.,
    ]);
    root.at("child/grandchild").near(
        "xformOp:transform",
        &[
            1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 5., 1.,
        ],
    );
    // Only the bound material is written.
    assert_eq!(root.at("Materials").names(), ["red"]);
    assert_eq!(selected.counts.entities, 2);
    assert_eq!(selected.counts.materials, 1);

    // A repeated ID and a descendant of a named ID are written once.
    let repeated = ids(&["grandchild", "parent", "other", "parent"]);
    let stage = parse(
        &document(&scene, Some(&repeated), MAX_OUTPUT_BYTES)
            .unwrap()
            .text,
    );
    assert_eq!(
        stage.at("Formora").names(),
        ["Materials", "other", "parent"]
    );

    let project = Project::with(&scene);
    let value = project.exported("out.usda", &["--ids", "child,other"]);
    assert_eq!(value["result"]["entities"], 3);
    assert_eq!(
        parse(&project.read("out.usda")).at("Formora").names(),
        ["Materials", "child", "other"]
    );
}

#[test]
fn prim_names_are_valid_unique_and_keep_the_id() {
    let mut scene = Scene::default();
    let expected = [
        ("plain_1", "plain_1"),
        ("_x", "_x"),
        ("a-b", "id_612d62"),
        ("a_b", "a_b"),
        ("1box", "id_31626f78"),
        ("id_x", "id_69645f78"),
        ("Geometry", "id_47656f6d65747279"),
        ("Materials", "id_4d6174657269616c73"),
        ("Camera", "id_43616d657261"),
        ("Light", "id_4c69676874"),
    ];
    for (id, _) in expected {
        scene
            .entities
            .insert(id.into(), entity(None, [0.; 3], EntityKind::Empty));
    }
    scene
        .materials
        .insert("9-red".into(), material([1., 0., 0., 1.]));
    let (_, stage) = export(&scene);
    for (id, name) in expected {
        assert_eq!(stage.at("Formora").at(name).text("formora:id"), id);
    }
    assert_eq!(
        stage
            .at("Formora/Materials/id_392d726564")
            .text("formora:id"),
        "9-red"
    );
    stage.assert_sorted();
}

#[test]
fn strings_are_escaped() {
    let name = "say \"hi\" \\ back\\x00\nnext\r\ttab \u{1} \u{7f} 中文 🌋 ) } #";
    let mut scene = Scene::default();
    let mut object = entity(None, [0.; 3], EntityKind::Empty);
    object.name = name.into();
    scene.entities.insert("object".into(), object);
    let (text, stage) = export(&scene);
    assert_eq!(stage.at("Formora/object").text("formora:name"), name);
    assert!(!text.contains(['\r', '\u{1}', '\u{7f}']));
    assert!(text.contains("中文 🌋"));
}

#[test]
fn numbers_have_the_shortest_round_trip_form() {
    let mut scene = one_asset(
        json!({"vertices":{"a":[0.1, 1.0 / 3.0, 0],"b":[1,0,0],"c":[0,1,0]},
               "triangles":{"t":triangle(["a","b","c"])}}),
        &[],
        None,
    );
    scene
        .entities
        .get_mut("object")
        .unwrap()
        .transform
        .translation = [0.1, 1.0 / 3.0, -2.5];
    let (text, _) = export(&scene);
    assert!(
        text.contains("(0.1, 0.3333333333333333, -2.5, 1)"),
        "{text}"
    );
    assert!(text.contains("(0.1, 0.33333334, 0)"), "{text}");
}

// ---- meshes ----

#[test]
fn polygons_stay_polygons_with_points_in_vertex_order() {
    let scene = one_asset(l_shape(), &[], None);
    let mesh = geometry(&scene);
    assert_eq!(mesh.kind, "Mesh");
    assert_eq!(mesh.text("formora:meshId"), "shape");
    mesh.floats(
        "points",
        &[
            0., 0., 0., 2., 0., 0., 2., 1., 0., 1., 1., 0., 1., 2., 0., 0., 2., 0.,
        ],
    );
    // Triangles first, then polygons.
    assert_eq!(mesh.integers("faceVertexCounts"), [3, 6]);
    assert_eq!(
        mesh.integers("faceVertexIndices"),
        [5, 3, 1, 0, 1, 2, 3, 4, 5]
    );
    mesh.floats("extent", &[0., 0., 0., 2., 2., 0.]);
    assert_eq!(mesh.text("subdivisionScheme"), "none");
    assert_eq!(mesh.text("orientation"), "rightHanded");
    assert!(!mesh.attributes.contains_key("primvars:st"));
    assert!(!mesh.attributes.contains_key("primvars:displayColor"));
    assert!(mesh.binding().is_none() && mesh.children.is_empty());
    let counts = document(&scene, None, MAX_OUTPUT_BYTES).unwrap().counts;
    assert_eq!((counts.meshes, counts.points, counts.faces), (1, 6, 2));
}

#[test]
fn flat_normals_use_newell_and_authored_normals_are_kept() {
    // The L turns the other way at v3. Newell's method still gives +Z for the whole
    // outline. The triangle v5, v3, v1 is on one line and has no normal.
    let mesh = geometry(&one_asset(l_shape(), &[], None));
    mesh.faces_varying("normals");
    let mut expected = [0.; 9].to_vec();
    expected.extend([0., 0., 1.].repeat(6));
    mesh.near("normals", &expected);

    let quad = |normal: Value, corners: Value| {
        let mut face = polygon(&["a", "b", "c", "d"]);
        face["normal"] = normal;
        face["corner_normals"] = corners;
        geometry(&one_asset(
            json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[1,1,1],"d":[0,1,1]},
                   "polygons":{"q":face}}),
            &[],
            None,
        ))
    };
    let s = std::f64::consts::FRAC_1_SQRT_2;
    quad(Value::Null, Value::Null).near("normals", &[0., -s, s].repeat(4));
    quad(json!([0, 0, 0]), Value::Null).near("normals", &[0., -s, s].repeat(4));
    quad(json!([1, 0, 0]), Value::Null).near("normals", &[1., 0., 0.].repeat(4));
    quad(
        json!([1, 0, 0]),
        json!([[0, 1, 0], [0, 0, 0], [0, 0, -1], [-1, 0, 0]]),
    )
    .near(
        "normals",
        &[0., 1., 0., 1., 0., 0., 0., 0., -1., -1., 0., 0.],
    );
}

#[test]
fn cubes_and_planes_become_meshes_that_face_outward() {
    let mut scene = Scene::default();
    scene.entities.insert(
        "object".into(),
        mesh_entity(Geometry::Cube { size: [2., 4., 6.] }, None),
    );
    let cube = geometry(&scene);
    assert_eq!(cube.integers("faceVertexCounts"), [4; 6]);
    let points = cube.numbers("points");
    let normals = cube.numbers("normals");
    for (face, corners) in cube.integers("faceVertexIndices").chunks(4).enumerate() {
        let p: Vec<_> = corners
            .iter()
            .map(|i| glam::DVec3::from_slice(&points[*i as usize * 3..]))
            .collect();
        let normal = (p[2] - p[0]).cross(p[3] - p[1]).normalize();
        assert!(normal.dot(p.iter().sum()) > 0., "face {face} faces inward");
        for corner in 0..4 {
            let written = glam::DVec3::from_slice(&normals[(face * 4 + corner) * 3..]);
            assert!((written - normal).length() < 1e-6);
        }
    }

    scene.entities.insert(
        "object".into(),
        mesh_entity(Geometry::Plane { size: [2., 4.] }, None),
    );
    let plane = geometry(&scene);
    plane.floats(
        "points",
        &[-1., -2., 0., 1., -2., 0., -1., 2., 0., 1., 2., 0.],
    );
    assert_eq!(plane.integers("faceVertexCounts"), [4]);
    assert_eq!(plane.integers("faceVertexIndices"), [0, 1, 3, 2]);
    plane.near("normals", &[0., 0., 1.].repeat(4));
}

#[test]
fn every_uv_layer_is_a_primvar_and_the_active_one_is_also_st() {
    let layers = ["detail", "base-2", "st", "normals"];
    let mut face = polygon(&["a", "b", "c"]);
    for (i, layer) in layers.iter().enumerate() {
        let u = i as f64;
        face["uv_layers"][layer] = json!([[u, 0], [u + 0.5, 0], [u, 0.25]]);
    }
    let mut value = json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]},
        "polygons":{"p":face},"uv_layout":{"layers":layers,"active":"base-2"}});
    let mesh = geometry(&one_asset(value.clone(), &[], None));
    let expected = |u: f64| [u, 0., u + 0.5, 0., u, 0.25];
    for (name, u) in [
        ("primvars:detail", 0.),
        ("primvars:id_626173652d32", 1.),
        ("primvars:st", 1.),
        ("primvars:id_7374", 2.),
        ("primvars:id_6e6f726d616c73", 3.),
    ] {
        mesh.floats(name, &expected(u));
        mesh.faces_varying(name);
        assert_eq!(mesh.attributes[name].kind, "texCoord2f[]");
    }

    // An active layer with the name `st` is written once.
    value["uv_layout"]["active"] = json!("st");
    let mesh = geometry(&one_asset(value.clone(), &[], None));
    mesh.floats("primvars:st", &expected(2.));
    assert!(!mesh.attributes.contains_key("primvars:id_7374"));

    // Without an active layer, the first one by name.
    value["uv_layout"]["active"] = Value::Null;
    geometry(&one_asset(value, &[], None)).floats("primvars:st", &expected(1.));
}

#[test]
fn a_uv_layer_that_a_face_lacks_is_reported_and_not_written() {
    let mut with = triangle(["a", "b", "c"]);
    with["uv_layers"] = json!({"half":[[0,0],[1,0],[0,1]],"full":[[0,0],[1,0],[0,1]]});
    let mut without = triangle(["a", "c", "b"]);
    without["uv_layers"] = json!({"full":[[0,0],[0,1],[1,0]]});
    let scene = one_asset(
        json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]},
               "triangles":{"t0":with,"t1":without}}),
        &[],
        None,
    );
    let mesh = geometry(&scene);
    assert!(!mesh.attributes.contains_key("primvars:half"));
    mesh.floats(
        "primvars:st",
        &[0., 0., 1., 0., 0., 1., 0., 0., 0., 1., 1., 0.],
    );
    let warnings = document(&scene, None, MAX_OUTPUT_BYTES).unwrap().warnings;
    assert_eq!(
        warned(&warnings),
        [(Some("shape"), "uv_layers", "usd.ignored")]
    );
}

#[test]
fn corner_colors_become_display_color() {
    let mut colored = polygon(&["a", "b", "c"]);
    colored["corner_colors"] = json!([[1, 0, 0, 1], [0, 1, 0, 0.5], [0.25, 0.5, 0.75, 1]]);
    colored["material_slot"] = json!(0);
    let mut plain = polygon(&["a", "c", "d"]);
    plain["material_slot"] = json!(0);
    let value = json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[1,1,0],"d":[0,1,0]},
        "polygons":{"p0":colored,"p1":plain},"material_slots":["blue"]});
    let scene = one_asset(value, &[("blue", [0., 0., 1., 0.25])], None);
    let mesh = geometry(&scene);
    mesh.floats(
        "primvars:displayColor",
        &[
            1., 0., 0., 0., 1., 0., 0.25, 0.5, 0.75, 0., 0., 1., 0., 0., 1., 0., 0., 1.,
        ],
    );
    mesh.floats("primvars:displayOpacity", &[1., 0.5, 1., 0.25, 0.25, 0.25]);
    mesh.faces_varying("primvars:displayColor");
    mesh.faces_varying("primvars:displayOpacity");
    let warnings = document(&scene, None, MAX_OUTPUT_BYTES).unwrap().warnings;
    assert_eq!(
        warned(&warnings),
        [(
            Some("shape"),
            "corner_colors",
            "usd.corner_colors_not_shaded"
        )]
    );

    // Opaque colors need no opacity primvar, and without a material nothing is unshaded.
    let mut face = polygon(&["a", "b", "c"]);
    face["corner_colors"] = json!([[1, 0, 0, 1], [1, 0, 0, 1], [1, 0, 0, 1]]);
    let scene = one_asset(
        json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]},
               "polygons":{"p0":face,"p1":polygon(&["a","c","b"])}}),
        &[],
        None,
    );
    let mesh = geometry(&scene);
    mesh.floats(
        "primvars:displayColor",
        &[
            1., 0., 0., 1., 0., 0., 1., 0., 0., 0.65, 0.68, 0.72, 0.65, 0.68, 0.72, 0.65, 0.68,
            0.72,
        ],
    );
    assert!(!mesh.attributes.contains_key("primvars:displayOpacity"));
    assert!(
        document(&scene, None, MAX_OUTPUT_BYTES)
            .unwrap()
            .warnings
            .is_empty()
    );
}

fn slots(faces: &[Option<usize>]) -> Value {
    let faces: serde_json::Map<_, _> = faces
        .iter()
        .enumerate()
        .map(|(i, slot)| {
            let mut face = polygon(&["a", "b", "c"]);
            face["material_slot"] = json!(slot);
            (format!("p{i}"), face)
        })
        .collect();
    json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]},"polygons":faces,
           "material_slots":["red","blue",null]})
}

const COLORS: [(&str, [f64; 4]); 3] = [
    ("red", [1., 0., 0., 1.]),
    ("blue", [0., 0., 1., 1.]),
    ("gold", [1., 1., 0., 1.]),
];

#[test]
fn each_used_material_slot_is_a_subset() {
    let value = slots(&[Some(1), Some(0), None, Some(1), Some(2)]);
    let mesh = geometry(&one_asset(value, &COLORS, None));
    assert_eq!(mesh.names(), ["slot_0", "slot_1", "slot_2"]);
    assert!(mesh.binding().is_none());
    assert_eq!(
        mesh.text("subsetFamily:materialBind:familyType"),
        "nonOverlapping"
    );
    for (name, faces, bound) in [
        ("slot_0", vec![1], Some("/Formora/Materials/red")),
        ("slot_1", vec![0, 3], Some("/Formora/Materials/blue")),
        ("slot_2", vec![4], None),
    ] {
        let subset = mesh.at(name);
        assert_eq!(subset.kind, "GeomSubset");
        assert_eq!(subset.integers("indices"), faces);
        assert_eq!(subset.text("elementType"), "face");
        assert_eq!(subset.text("familyName"), "materialBind");
        assert_eq!(subset.binding(), bound);
        if bound.is_some() {
            assert_eq!(
                subset.metadata["apiSchemas"],
                Item::List(vec![Item::Text("MaterialBindingAPI".into())])
            );
        }
    }
    let mesh = geometry(&one_asset(slots(&[Some(0), Some(1)]), &COLORS, None));
    assert_eq!(
        mesh.text("subsetFamily:materialBind:familyType"),
        "partition"
    );
}

#[test]
fn the_entity_material_replaces_every_slot() {
    let value = slots(&[Some(0), Some(2), None]);
    let mesh = geometry(&one_asset(value, &COLORS, Some("gold")));
    let gold = Some("/Formora/Materials/gold");
    assert_eq!(mesh.binding(), gold);
    assert_eq!(mesh.names(), ["slot_0", "slot_2"]);
    assert!(mesh.children.iter().all(|subset| subset.binding() == gold));
}

#[test]
fn materials_are_preview_surfaces() {
    let mut scene = Scene::default();
    scene.materials.insert(
        "glass".into(),
        Material {
            base_color: [0.1, 0.2, 0.3, 0.4],
            roughness: 0.05,
            metallic: 0.9,
        },
    );
    // A material that nothing uses is still part of the whole scene.
    let (_, stage) = export(&scene);
    let material = stage.at("Formora/Materials/glass");
    assert_eq!(material.kind, "Material");
    assert_eq!(
        material.value("outputs:surface.connect"),
        &Item::Path("/Formora/Materials/glass/Surface.outputs:surface".into())
    );
    let shader = material.at("Surface");
    assert_eq!(shader.kind, "Shader");
    assert_eq!(shader.text("info:id"), "UsdPreviewSurface");
    shader.floats("inputs:diffuseColor", &[0.1, 0.2, 0.3]);
    shader.floats("inputs:opacity", &[0.4]);
    shader.floats("inputs:roughness", &[0.05]);
    shader.floats("inputs:metallic", &[0.9]);
}

#[test]
fn cameras_and_lights_are_written() {
    let mut scene = Scene::default();
    scene.entities.insert(
        "eye".into(),
        entity(
            None,
            [0., -5., 1.],
            EntityKind::Camera {
                vertical_fov_degrees: 90.,
                near: 0.1,
                far: 250.,
            },
        ),
    );
    scene.entities.insert(
        "lamp".into(),
        entity(
            None,
            [0., 0., 3.],
            EntityKind::Light {
                color: [1., 0.5, 0.25],
                intensity: 150.,
            },
        ),
    );
    let exported = document(&scene, None, MAX_OUTPUT_BYTES).unwrap();
    assert_eq!((exported.counts.cameras, exported.counts.lights), (1, 1));
    assert!(exported.warnings.is_empty());
    let stage = parse(&exported.text);
    let camera = stage.at("Formora/eye/Camera");
    assert_eq!(camera.kind, "Camera");
    assert_eq!(camera.text("projection"), "perspective");
    camera.floats("verticalAperture", &[24.]);
    camera.floats("horizontalAperture", &[36.]);
    // 12 / tan(45 degrees).
    camera.near("focalLength", &[12.]);
    camera.floats("clippingRange", &[0.1, 250.]);
    let light = stage.at("Formora/lamp/Light");
    assert_eq!(light.kind, "SphereLight");
    light.floats("inputs:color", &[1., 0.5, 0.25]);
    light.floats("inputs:intensity", &[150.]);
    light.floats("inputs:radius", &[0.]);
    light.floats("treatAsPoint", &[1.]);
}

// ---- warnings ----

/// Every kind of data that the file cannot hold.
fn unexportable() -> Scene {
    let ids = json!({"v0":1,"v1":2,"v2":3,"v3":4});
    let mut smooth = polygon(&["v0", "v1", "v2"]);
    smooth["smooth"] = json!(true);
    let mut value = json!({
        "vertices":{"v0":[0,0,0],"v1":[1,0,0],"v2":[0,1,0],"v3":[0,0,1]},
        "polygons":{"p":smooth},
        "triangles":{"t":triangle(["v0","v2","v1"])},
        "edges":{"e0":["v0","v1"],"e1":["v1","v2"],"e2":["v2","v0"],"loose":["v0","v3"]},
        "material_slots":[null,null],
        "active_material_index":1,
        "recipe":{"primitive":{"kind":"cube"},"max_components":8,"edited":true},
        "editing":{},
        "diagnostics":["some_code"],
        "vertex_groups":["skin"],
        "vertex_weights":{"v0":{"skin":0.5}},
        "edge_seams":["e0"],
        "smooth_triangles":["t"],
    });
    value["integer_attributes"] = json!({"vertices":{"group":ids}});
    let mut scene = one_asset(value, &[], None);
    scene
        .entities
        .insert("copy".into(), asset_entity("shape", None));
    scene
        .mesh_assets
        .insert("unused".into(), asset(l_shape()).into());
    scene.entities.insert(
        "eye".into(),
        entity(
            None,
            [0.; 3],
            EntityKind::Camera {
                vertical_fov_degrees: 60.,
                near: 0.1,
                far: 10.,
            },
        ),
    );
    scene.active_camera = Some("eye".into());
    scene.doors.insert(
        "door".into(),
        Door {
            entity: "object".into(),
            closed_rotation: [0., 0., 0., 1.],
            open_rotation: [0., 0., 1., 0.],
            duration_seconds: 1.,
            progress: 0.,
            target_open: false,
            trigger_revision: 0,
        },
    );
    for entity in [Some("object"), None] {
        scene.annotations.push(Annotation {
            entity: entity.map(str::to_owned),
            position: [0.; 3],
            text: "note".into(),
        });
    }
    scene.time_seconds = 2.;
    scene.authoring_context = Some(json!({"tool":"move"}));
    scene.object_context = Some(json!({"states":{"object":{"hidden":true}}}));
    scene
}

const ASSET_FIELDS: [&str; 11] = [
    "active_material_index",
    "diagnostics",
    "edge_seams",
    "edges",
    "editing",
    "integer_attributes",
    "recipe",
    "smooth",
    "smooth_triangles",
    "vertex_groups",
    "vertex_weights",
];

#[test]
fn everything_that_the_file_cannot_hold_is_named_once_and_in_order() {
    let exported = document(&unexportable(), None, MAX_OUTPUT_BYTES).unwrap();
    let mut expected: Vec<(Option<&str>, &str)> = vec![
        (None, "annotations"),
        (None, "authoring_context"),
        (None, "object_context"),
        (None, "time_seconds"),
        (Some("eye"), "active_camera"),
        (Some("object"), "annotations"),
        (Some("object"), "door"),
    ];
    // Two entities use the asset, and it is reported once.
    expected.extend(ASSET_FIELDS.map(|field| (Some("shape"), field)));
    expected.push((Some("unused"), "mesh_asset"));
    let expected: Vec<_> = expected
        .into_iter()
        .map(|(id, field)| (id, field, "usd.ignored"))
        .collect();
    assert_eq!(warned(&exported.warnings), expected);
    assert_eq!((exported.counts.meshes, exported.counts.faces), (2, 4));
}

#[test]
fn a_selection_reports_only_its_own_data_and_the_scene() {
    let selected = document(&unexportable(), Some(&ids(&["copy"])), MAX_OUTPUT_BYTES).unwrap();
    let mut expected: Vec<(Option<&str>, &str)> = vec![
        (None, "authoring_context"),
        (None, "object_context"),
        (None, "time_seconds"),
    ];
    expected.extend(ASSET_FIELDS.map(|field| (Some("shape"), field)));
    let actual: Vec<_> = warned(&selected.warnings)
        .into_iter()
        .map(|(id, field, _)| (id, field))
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn a_slot_material_that_is_not_written_is_reported() {
    let lost = |scene: &Scene, selection: Option<&[&str]>| {
        let selection = selection.map(ids);
        let exported = document(scene, selection.as_deref(), MAX_OUTPUT_BYTES).unwrap();
        let named = |w: &formora::usd::Warning| w.field == "material_slots";
        exported
            .warnings
            .iter()
            .filter(|w| named(w))
            .map(|w| (w.code, w.id.clone()))
            .collect::<Vec<_>>()
    };
    let reported = vec![("usd.ignored", Some("shape".to_owned()))];
    let both = slots(&[Some(0), Some(1)]);
    assert!(lost(&one_asset(both.clone(), &COLORS, None), None).is_empty());
    // No face uses the slot of blue.
    let unused = one_asset(slots(&[Some(0), Some(2)]), &COLORS, None);
    assert_eq!(lost(&unused, None), reported);
    // The entity material replaces red and blue.
    let replaced = one_asset(both.clone(), &COLORS, Some("gold"));
    assert_eq!(lost(&replaced, None), reported);
    // Replacing a material by itself loses nothing.
    let mut same = slots(&[Some(0)]);
    same["material_slots"] = json!(["red"]);
    assert!(lost(&one_asset(same, &COLORS, Some("red")), None).is_empty());
    // Only the entities of the file count.
    let mut shared = one_asset(both, &COLORS, None);
    shared
        .entities
        .insert("painted".into(), asset_entity("shape", Some("gold")));
    assert!(lost(&shared, Some(&["object"])).is_empty());
    assert_eq!(lost(&shared, Some(&["object", "painted"])), reported);
    // The slot materials are still written for the entity that keeps them.
    let written = |selection: &[&str]| {
        let exported = document(&shared, Some(&ids(selection)), MAX_OUTPUT_BYTES).unwrap();
        exported.counts.materials
    };
    assert_eq!(written(&["painted"]), 1);
    assert_eq!(written(&["object", "painted"]), 3);
}

#[test]
fn the_command_returns_the_warnings() {
    let scene = unexportable();
    let project = Project::with(&scene);
    let value = project.exported("out.usda", &[]);
    let expected = document(&scene, None, MAX_OUTPUT_BYTES).unwrap().warnings;
    assert_eq!(value["warnings"], serde_json::to_value(expected).unwrap());
    assert_eq!(value["warnings"][0]["id"], Value::Null);
    assert_eq!(value["warnings"][0]["field"], "annotations");
}

// ---- limits and errors ----

#[test]
fn the_output_size_is_bounded() {
    assert_eq!(MAX_OUTPUT_BYTES, 256 * 1024 * 1024);
    let scene = hierarchy();
    let length = document(&scene, None, MAX_OUTPUT_BYTES).unwrap().text.len();
    assert_eq!(document(&scene, None, length).unwrap().text.len(), length);
    for limit in [0, 100, length - 1] {
        let error = document(&scene, None, limit).unwrap_err();
        assert_eq!(
            (error.code, error.path.as_str()),
            ("limit.exceeded", "/output")
        );
    }
}

/// Entities that share a mesh must not each cost a walk over it before the size limit
/// is checked.
#[test]
fn a_shared_mesh_is_read_once_to_find_the_materials_of_a_selection() {
    let faces: serde_json::Map<_, _> = (0..20_000)
        .map(|i| (format!("t{i}"), triangle(["a", "b", "c"])))
        .collect();
    let mut scene = one_asset(
        json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]},"triangles":faces}),
        &[],
        None,
    );
    let names: Vec<_> = (0..4_000).map(|i| format!("e{i}")).collect();
    for name in &names {
        scene
            .entities
            .insert(name.clone(), asset_entity("shape", None));
    }
    let started = std::time::Instant::now();
    let error = document(&scene, Some(&names), 0).unwrap_err();
    assert_eq!(error.code, "limit.exceeded");
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 5, "{elapsed:?}");
}

#[test]
fn the_library_refuses_bad_ids_and_invalid_scenes() {
    let scene = hierarchy();
    let refused = |scene: &Scene, selection: Option<&[String]>| {
        let error = document(scene, selection, MAX_OUTPUT_BYTES).unwrap_err();
        (error.code, error.path)
    };
    assert_eq!(
        refused(&scene, Some(&ids(&["parent", "nobody"]))),
        ("entity.not_found", "/ids/1".into())
    );
    assert_eq!(
        refused(&scene, Some(&[])),
        ("usd.invalid_request", "/ids".into())
    );
    let mut broken = scene.clone();
    broken.entities.get_mut("child").unwrap().parent = Some("nobody".into());
    assert_eq!(refused(&broken, None), ("scene.invalid", "/scene".into()));
}

#[test]
fn numbers_beyond_the_float_range_are_refused() {
    let scene = one_asset(
        json!({"vertices":{"a":[0,0,0],"b":[1e39,0,0],"c":[0,1,0]},
               "triangles":{"t":triangle(["a","b","c"])}}),
        &[],
        None,
    );
    let error = document(&scene, None, MAX_OUTPUT_BYTES).unwrap_err();
    assert_eq!(error.code, "usd.value_out_of_range");
    assert_eq!(error.path, "/mesh_assets/shape/vertices/b");

    let project = Project::with(&scene);
    fs::write(project.path("out.usda"), "keep").unwrap();
    let output = project.export("scene.json", "out.usda", &["--overwrite", "true"]);
    assert_error(
        &document_of(&output, 1),
        "usd.value_out_of_range",
        "/mesh_assets/shape/vertices/b",
    );
    assert_eq!(project.read("out.usda"), "keep");
    assert_eq!(project.files(), ["out.usda", "scene.json"]);
}

#[test]
fn a_deep_hierarchy_does_not_overflow() {
    let mut scene = Scene::default();
    for i in 0..1000 {
        let parent = (i > 0).then(|| format!("e{:04}", i - 1));
        scene.entities.insert(
            format!("e{i:04}"),
            entity(parent.as_deref(), [0.; 3], EntityKind::Empty),
        );
    }
    let exported = document(&scene, None, MAX_OUTPUT_BYTES).unwrap();
    assert_eq!(exported.counts.entities, 1000);
    assert_eq!(exported.text.matches('{').count(), 1001);
    assert_eq!(exported.text.matches('}').count(), 1001);
}

#[test]
fn an_existing_target_needs_overwrite() {
    let project = Project::with(&hierarchy());
    fs::write(project.path("out.usda"), "keep").unwrap();
    for more in [&[] as &[&str], &["--overwrite", "false"]] {
        let output = project.export("scene.json", "out.usda", more);
        assert_error(&document_of(&output, 1), "usd.output_exists", "/output");
        assert_eq!(project.read("out.usda"), "keep");
    }
    project.exported("out.usda", &["--overwrite", "true"]);
    assert!(project.read("out.usda").starts_with("#usda 1.0\n"));
    project.exported("new.usda", &["--overwrite", "true"]);
    assert_eq!(project.files(), ["new.usda", "out.usda", "scene.json"]);
}

#[test]
fn the_source_scene_is_never_the_target() {
    // A scene can have any name, also the extension of the output.
    let project = Project::new();
    hierarchy().save(&project.path("scene.usda")).unwrap();
    let before = project.read("scene.usda");
    let refused = |output: &str| {
        for more in [&[] as &[&str], &["--overwrite", "true"]] {
            let result = project.export("scene.usda", output, more);
            assert_error(&document_of(&result, 1), "usd.output_is_source", "/output");
            assert_eq!(project.read("scene.usda"), before);
        }
    };
    refused("scene.usda");
    refused("./scene.usda");
    refused(project.path("scene.usda").to_str().unwrap());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(project.path("scene.usda"), project.path("soft.usda")).unwrap();
        refused("soft.usda");
        fs::hard_link(project.path("scene.usda"), project.path("hard.usda")).unwrap();
        refused("hard.usda");
    }
    // Only on a file system that ignores case is this the same file.
    if project.path("SCENE.usda").exists() {
        refused("SCENE.usda");
    }
}

#[test]
fn other_formats_are_refused() {
    let project = Project::with(&hierarchy());
    for output in ["out.usdc", "out.usdz", "out.usd", "out", "scene.json"] {
        let result = project.export("scene.json", output, &["--overwrite", "true"]);
        let value = document_of(&result, 1);
        // The scene file is refused for either reason.
        if output != "scene.json" {
            assert_error(&value, "usd.unsupported_format", "/output");
        }
        assert_eq!(value["ok"], false);
    }
    assert_eq!(project.files(), ["scene.json"]);
}

#[test]
fn a_write_that_fails_leaves_nothing() {
    let project = Project::with(&hierarchy());
    let output = project.export("scene.json", "missing/out.usda", &[]);
    assert_error(&document_of(&output, 1), "usd.write_failed", "/output");
    fs::create_dir(project.path("folder.usda")).unwrap();
    let output = project.export("scene.json", "folder.usda", &["--overwrite", "true"]);
    assert_error(&document_of(&output, 1), "usd.write_failed", "/output");
    assert_eq!(project.files(), ["folder.usda", "scene.json"]);
}

#[test]
fn malformed_and_missing_scenes_are_refused() {
    let project = Project::with(&hierarchy());
    let whole = project.read("scene.json");
    let missing = project.export("nothing.json", "out.usda", &[]);
    assert_error(&document_of(&missing, 1), "scene.unreadable", "/scene");
    let inputs = [
        String::new(),
        "{".into(),
        "[]".into(),
        "null".into(),
        whole[..whole.len() / 2].to_owned(),
        whole.replace("\"schema_version\": 1", "\"schema_version\": 2"),
        whole.replace("\"time_seconds\": 0.0", "\"time_seconds\": NaN"),
        whole.replace("\"parent\": \"parent\"", "\"parent\": \"nobody\""),
        whole.replace("\"grandchild\": {", "\"child\": {"),
        "[".repeat(100_000),
    ];
    for input in inputs {
        assert_ne!(input, whole);
        fs::write(project.path("bad.json"), &input).unwrap();
        let output = project.export("bad.json", "out.usda", &[]);
        assert_error(&document_of(&output, 1), "scene.invalid", "/scene");
    }
    let output = project.export("scene.json", "out.usda", &["--ids", "nobody"]);
    assert_error(&document_of(&output, 1), "entity.not_found", "/ids/0");
    assert_eq!(project.files(), ["bad.json", "scene.json"]);
}

#[test]
fn a_wrong_command_line_exits_with_64() {
    let project = Project::with(&hierarchy());
    let full = [
        "usd",
        "export",
        "--scene",
        "scene.json",
        "--output",
        "o.usda",
    ];
    let with = |more: &[&'static str]| [&full[..], more].concat();
    for args in [
        vec!["usd"],
        vec!["usd", "import"],
        vec!["usd", "export"],
        vec!["usd", "export", "--scene", "scene.json"],
        vec!["usd", "export", "--output", "o.usda"],
        with(&["--unknown", "1"]),
        with(&["--ids"]),
        with(&["--ids", ""]),
        with(&["--ids", "child,,other"]),
        with(&["--overwrite"]),
        with(&["--overwrite", "yes"]),
        with(&["--output", "p.usda"]),
    ] {
        let output = project.run(&args, "");
        assert_eq!(output.status.code(), Some(64), "{args:?}");
        // Without the flags of the old command, `usd export` is the operation, and a
        // wrong command line of an operation also answers on standard output.
        if args.get(1) == Some(&"export") && !args.contains(&"--scene") {
            let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(answer["error"]["code"], "cli.usage", "{args:?}");
            assert_eq!(answer["operation"], "usd.export", "{args:?}");
        } else {
            assert!(output.stdout.is_empty(), "{args:?}");
        }
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("usd export"),
            "{args:?}"
        );
    }
    assert_eq!(project.files(), ["scene.json"]);
}

// ---- MCP ----

#[test]
fn the_mcp_tool_returns_the_same_document_and_file() {
    let mut scene = hierarchy();
    scene.revision = 3;
    let project = Project::with(&scene);
    let before = project.read("scene.json");
    let cli = project.exported("cli.usda", &["--ids", "child"]);
    let call = |id: u64, arguments: Value| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
               "params":{"name":"usd_export","arguments":arguments}})
    };
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},
            "clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        call(3, json!({"output":"mcp.usda","ids":["child"]})),
        call(4, json!({"output":"mcp.usda"})),
        call(5, json!({"output":"mcp.usda","ids":[],"overwrite":true})),
        call(6, json!({"output":"mcp.usda","overwrite":true,"scene":"x"})),
        call(
            7,
            json!({"output":"mcp.usda","ids":["child"],"overwrite":true}),
        ),
    ];
    let input: String = requests.iter().map(|r| r.to_string() + "\n").collect();
    let output = project.run(&["mcp", "--scene", "scene.json"], &input);
    assert!(output.status.success());
    let replies: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let tool = replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "usd_export")
        .expect("usd_export is listed");
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    let properties = tool["inputSchema"]["properties"].as_object().unwrap();
    assert_eq!(
        properties.keys().collect::<Vec<_>>(),
        ["ids", "output", "overwrite"]
    );
    assert_eq!(tool["inputSchema"]["required"], json!(["output"]));

    let success = &replies[2]["result"];
    assert_eq!(success["isError"], false, "{success}");
    let mut expected = cli;
    expected["result"]["output"] = json!("mcp.usda");
    assert_eq!(success["structuredContent"], expected);
    assert_eq!(project.read("mcp.usda"), project.read("cli.usda"));

    for (reply, code, path) in [
        (&replies[3], "usd.output_exists", "/output"),
        (&replies[4], "usd.invalid_request", "/ids"),
    ] {
        assert_eq!(reply["result"]["isError"], true);
        assert_error(&reply["result"]["structuredContent"], code, path);
    }
    assert_eq!(replies[5]["result"]["isError"], true);
    assert_eq!(replies[6]["result"]["isError"], false);
    assert_eq!(project.read("scene.json"), before);
}

// ---- reference tools ----

#[test]
fn the_openusd_tools_accept_the_output() {
    let tools = ["/usr/bin/usdchecker", "/usr/bin/usdcat"];
    if !tools.iter().all(|tool| Path::new(tool).exists()) {
        eprintln!("skipped: usdchecker and usdcat are not installed");
        return;
    }
    // Every prim type of the profile, with names and strings that need escapes.
    let mut face = polygon(&["a", "b", "c", "d"]);
    face["material_slot"] = json!(0);
    face["uv_layers"] = json!({"map-1":[[0,0],[1,0],[1,1],[0,1]]});
    face["corner_colors"] = json!([[1, 0, 0, 1], [0, 1, 0, 0.5], [0, 0, 1, 1], [1, 1, 1, 1]]);
    let mut scene = one_asset(
        json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[1,1,0],"d":[0,1,0]},
               "polygons":{"p":face},"material_slots":["9-red"],
               "uv_layout":{"layers":["map-1"],"active":"map-1"}}),
        &[("9-red", [1., 0., 0., 0.5])],
        None,
    );
    let mut named = mesh_entity(Geometry::Cube { size: [1.; 3] }, Some("9-red"));
    named.name = "say \"hi\" \\ back\nnext\ttab \u{1} 中文".into();
    named.parent = Some("object".into());
    scene.entities.insert("a-cube".into(), named);
    scene.entities.insert(
        "eye".into(),
        entity(
            None,
            [0., -5., 1.],
            EntityKind::Camera {
                vertical_fov_degrees: 60.,
                near: 0.1,
                far: 100.,
            },
        ),
    );
    scene.entities.insert(
        "lamp".into(),
        entity(
            None,
            [0., 0., 3.],
            EntityKind::Light {
                color: [1.; 3],
                intensity: 100.,
            },
        ),
    );
    let project = Project::with(&scene);
    project.exported("out.usda", &[]);
    for tool in tools {
        let output = Command::new(tool)
            .arg(project.path("out.usda"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{tool}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

// ---- edges of the value ranges ----

#[test]
fn very_large_and_small_numbers_take_an_exponent() {
    let mut scene = Scene::default();
    scene.entities.insert(
        "object".into(),
        entity(
            None,
            [1e300, 1e-300, 1e15],
            EntityKind::Light {
                color: [1e30, 0., 0.],
                intensity: 1e20,
            },
        ),
    );
    let (text, stage) = export(&scene);
    assert!(
        text.contains("(1e300, 1e-300, 1000000000000000, 1)"),
        "{text}"
    );
    let light = stage.at("Formora/object/Light");
    light.floats("inputs:color", &[1e30, 0., 0.]);
    light.floats("inputs:intensity", &[1e20]);
}

#[test]
fn every_float_that_is_too_large_names_its_element() {
    let refused = |scene: &Scene| {
        let error = document(scene, None, MAX_OUTPUT_BYTES).unwrap_err();
        assert_eq!(error.code, "usd.value_out_of_range");
        error.path
    };
    let one = |content| {
        let mut scene = Scene::default();
        scene
            .entities
            .insert("object".into(), entity(None, [0.; 3], content));
        scene
    };
    let camera = |vertical_fov_degrees, near, far| {
        one(EntityKind::Camera {
            vertical_fov_degrees,
            near,
            far,
        })
    };
    let light = |color, intensity| one(EntityKind::Light { color, intensity });
    let cube = Geometry::Cube { size: [1e39; 3] };
    for (scene, field) in [
        (camera(60., 1e39, 1e40), "near"),
        (camera(60., 1., 1e39), "far"),
        (camera(1e-40, 1., 2.), "vertical_fov_degrees"),
        (light([1e39, 0., 0.], 1.), "color"),
        (light([1.; 3], 1e39), "intensity"),
        (
            one(EntityKind::Mesh {
                geometry: cube,
                material: None,
            }),
            "geometry/size",
        ),
    ] {
        assert_eq!(refused(&scene), format!("/entities/object/content/{field}"));
    }

    let mut face = triangle(["a", "b", "c"]);
    face["uv_layers"] = json!({"u/v~":[[0,0],[1e39,0],[0,1]]});
    let scene = one_asset(
        json!({"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0]},"triangles":{"t":face}}),
        &[],
        None,
    );
    assert_eq!(
        refused(&scene),
        "/mesh_assets/shape/triangles/t/uv_layers/u~1v~0"
    );
}

#[test]
fn a_name_with_a_nul_is_reported_because_usd_strings_end_there() {
    let mut scene = Scene::default();
    let mut object = entity(None, [0.; 3], EntityKind::Empty);
    object.name = "before\0after".into();
    scene.entities.insert("object".into(), object);
    let exported = document(&scene, None, MAX_OUTPUT_BYTES).unwrap();
    assert_eq!(
        warned(&exported.warnings),
        [(Some("object"), "name", "usd.ignored")]
    );
}

#[test]
fn object_state_in_another_shape_is_reported() {
    let mut scene = hierarchy();
    for context in [
        json!({"other": 1}),
        json!({"states": []}),
        json!({"states": {"child": 1}}),
        json!([1]),
    ] {
        scene.object_context = Some(context.clone());
        let warnings = document(&scene, None, MAX_OUTPUT_BYTES).unwrap().warnings;
        assert_eq!(
            warned(&warnings),
            [(None, "object_context", "usd.ignored")],
            "{context}"
        );
    }
}

#[test]
fn a_mesh_without_vertices_is_written_without_an_extent() {
    let scene = one_asset(json!({"vertices":{}}), &[], None);
    let mesh = geometry(&scene);
    assert!(mesh.integers("faceVertexCounts").is_empty());
    assert!(!mesh.attributes.contains_key("extent"));
}

#[cfg(unix)]
#[test]
fn a_link_to_nothing_is_an_existing_target() {
    let project = Project::with(&hierarchy());
    std::os::unix::fs::symlink(project.path("gone"), project.path("out.usda")).unwrap();
    let output = project.export("scene.json", "out.usda", &[]);
    assert_error(&document_of(&output, 1), "usd.output_exists", "/output");
    // With overwrite the link is replaced, and nothing is written where it pointed.
    project.exported("out.usda", &["--overwrite", "true"]);
    assert_eq!(project.files(), ["out.usda", "scene.json"]);
}
