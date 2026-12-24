//! `schema::check` against the schemas that `schemars` generates and against some written by hand.
use formora_core::error::Code;
use formora_core::mesh::MeshAsset;
use formora_core::scene::{Entity, Transform};
use formora_core::schema::{check, unknown_keywords};
use schemars::schema_for;
use serde_json::{Value, json};

fn entity() -> Value {
    json!({
        "name": "Box", "parent": null,
        "transform": {"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]},
        "content": {"kind": "mesh", "geometry": {"kind": "cube", "size": [1, 1, 1]}, "material": null}
    })
}

#[track_caller]
fn refuses(schema: &Value, value: &Value, code: Code, path: &str) {
    let error = check(schema, value).expect_err(&value.to_string());
    assert_eq!(
        (error.code, error.path.as_str()),
        (code, path),
        "{value}: {error}"
    );
}

#[test]
fn a_nested_mistake_has_its_own_path() {
    let schema = json!(schema_for!(Entity));
    assert_eq!(check(&schema, &entity()), Ok(()));
    // The variant that `kind` selects decides, also two levels down.
    for (at, value) in [
        ("/transform/scale", json!([1, 1])),
        ("/transform/scale/1", json!("1")),
        ("/content/geometry/size/2", json!(true)),
        ("/content/kind", json!("sphere")),
        ("/name", json!(null)),
    ] {
        let mut changed = entity();
        *changed.pointer_mut(at).unwrap() = value;
        refuses(&schema, &changed, Code::InputInvalid, at);
    }
    for (at, field) in [
        ("", "nmae"),
        ("/transform", "scal"),
        ("/content", "size"),
        ("/content/geometry", "radius"),
    ] {
        let mut changed = entity();
        changed.pointer_mut(at).unwrap()[field] = json!(1);
        let path = format!("{at}/{field}");
        refuses(&schema, &changed, Code::InputUnknownField, &path);
    }
    let mut missing = entity();
    missing["content"]
        .as_object_mut()
        .unwrap()
        .remove("geometry");
    refuses(&schema, &missing, Code::InputInvalid, "/content/geometry");
}

#[test]
fn an_unknown_field_gets_a_close_name() {
    let mut value = json!({"translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1]});
    value["precison"] = json!("f64");
    let error = check(&json!(schema_for!(Transform)), &value).unwrap_err();
    assert!(error.hint.contains("precision"), "{}", error.hint);
}

#[test]
fn the_elements_of_a_map_are_checked() {
    let schema = json!(schema_for!(MeshAsset));
    let mut asset = json!({
        "vertices": {"a": [0, 0, 0], "b/1": [1, 0, 0]}, "triangles": {}, "material_slots": []
    });
    assert_eq!(check(&schema, &asset), Ok(()));
    asset["vertices"]["b/1"] = json!([1, 0]);
    refuses(&schema, &asset, Code::InputInvalid, "/vertices/b~11");
}

#[test]
fn numbers_lists_and_choices_keep_their_limits() {
    let number_or_null = json!({"anyOf": [{"type": "number"}, {"type": "null"}]});
    let two_rules = json!({"allOf": [{"type": "number"}, {"minimum": 2}]});
    let reference = json!({"$ref": "#/$defs/n", "$defs": {"n": {"type": "number"}}});
    for (schema, good, bad) in [
        (json!({"type": "integer"}), json!(3), json!(3.5)),
        (
            json!({"type": "integer", "minimum": 0}),
            json!(0),
            json!(-1),
        ),
        (
            json!({"type": "number", "maximum": 1}),
            json!(1),
            json!(1.0001),
        ),
        (
            json!({"type": "number", "exclusiveMinimum": 0}),
            json!(1e-300),
            json!(0),
        ),
        (
            json!({"type": "number", "exclusiveMaximum": 180}),
            json!(179.9),
            json!(180),
        ),
        (json!({"type": ["string", "null"]}), json!(null), json!(1)),
        (
            json!({"type": "string", "minLength": 1}),
            json!("a"),
            json!(""),
        ),
        // Characters count, not bytes.
        (
            json!({"type": "string", "maxLength": 2}),
            json!("éé"),
            json!("ééé"),
        ),
        (json!({"enum": ["a", "b"]}), json!("b"), json!("c")),
        (json!({"const": 1}), json!(1), json!(2)),
        (
            json!({"type": "array", "minItems": 1}),
            json!([1]),
            json!([]),
        ),
        (
            json!({"type": "array", "maxItems": 2}),
            json!([1, 2]),
            json!([1, 2, 3]),
        ),
        (
            json!({"type": "array", "uniqueItems": true}),
            json!([1, 2]),
            json!([1, 1]),
        ),
        (number_or_null, json!(null), json!("x")),
        (two_rules, json!(2), json!(1)),
        (reference, json!(1), json!("1")),
    ] {
        assert_eq!(check(&schema, &good), Ok(()), "{schema} {good}");
        refuses(&schema, &bad, Code::InputInvalid, "");
    }
    assert_eq!(check(&json!(true), &json!({"any": "thing"})), Ok(()));
    let pair = json!({"type": "array", "prefixItems": [{"type": "string"}, {"type": "number"}]});
    assert_eq!(check(&pair, &json!(["a", 1])), Ok(()));
    refuses(&pair, &json!(["a", "b"]), Code::InputInvalid, "/1");
}

#[test]
fn a_schema_that_refers_to_itself_ends() {
    let tree = json!({"$ref": "#/$defs/t", "$defs": {"t": {
        "type": "object", "additionalProperties": false,
        "properties": {"child": {"$ref": "#/$defs/t"}}
    }}});
    assert_eq!(check(&tree, &json!({"child": {"child": {}}})), Ok(()));
    let wrong = json!({"child": {"chlid": {}}});
    refuses(&tree, &wrong, Code::InputUnknownField, "/child/chlid");
    // A plugin can give these. They are mistakes, not an endless loop or a panic.
    let circle = json!({"$ref": "#/$defs/a", "$defs": {"a": {"$ref": "#/$defs/a"}}});
    assert!(check(&circle, &json!(1)).is_err());
    assert!(check(&json!({"$ref": "#/$defs/none"}), &json!(1)).is_err());
}

#[test]
fn unknown_keywords_are_found_where_they_are() {
    for schema in [
        json!(schema_for!(Entity)),
        json!(schema_for!(MeshAsset)),
        json!(true),
    ] {
        assert_eq!(unknown_keywords(&schema), Vec::<String>::new());
    }
    // A field that is called like a keyword is not one.
    let schema = json!({"type": "object", "properties": {
        "b": {"items": {"if": true}}, "dependentRequired": {"type": "string", "not": {}}
    }});
    assert_eq!(
        unknown_keywords(&schema),
        [
            "/properties/b/items/if",
            "/properties/dependentRequired/not"
        ]
    );
}

#[test]
fn an_integer_fits_its_rust_type() {
    let schema = json!({"type": "integer", "format": "uint32", "minimum": 0});
    check(&schema, &json!(u32::MAX)).unwrap();
    refuses(
        &schema,
        &json!(u64::from(u32::MAX) + 1),
        Code::InputInvalid,
        "",
    );
    let schema = json!({"type": "integer", "format": "int8"});
    check(&schema, &json!(-128)).unwrap();
    refuses(&schema, &json!(-129), Code::InputInvalid, "");
    // A format that says nothing about a range.
    check(
        &json!({"type": "number", "format": "double"}),
        &json!(1e300),
    )
    .unwrap();
}
