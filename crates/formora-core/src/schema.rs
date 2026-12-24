//! Checks JSON against the JSON Schema of an operation, and names the field that is wrong.
use crate::error::{Code, Error, did_you_mean, quoted};
use crate::json::pointer;
use serde_json::{Map, Number, Value};

/// Keywords whose value is one schema, a list of schemas, or a map of schemas.
const ONE: [&str; 2] = ["items", "additionalProperties"];
const LIST: [&str; 4] = ["prefixItems", "oneOf", "anyOf", "allOf"];
const MAP: [&str; 2] = ["properties", "$defs"];
/// Every other keyword that [`check`] applies, or that says nothing about the value.
const PLAIN: [&str; 21] = [
    "type",
    "required",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minLength",
    "maxLength",
    "pattern",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "enum",
    "const",
    "$ref",
    "title",
    "description",
    "default",
    "examples",
    "format",
    "$schema",
];

type Result<T> = std::result::Result<T, Error>;

/// Accepts `value`, or says where it breaks `schema`.
///
/// It knows the keywords that `schemars` generates from Rust types: see `docs/operations.md`.
/// A plugin gives a schema without a Rust type, so this check cannot be left to `serde`.
pub fn check(schema: &Value, value: &Value) -> Result<()> {
    Check { root: schema }.value(schema, value, &At::Root, &mut Vec::new())
}

/// The keywords in `schema` that [`check`] does not know, each as a JSON Pointer.
pub fn unknown_keywords(schema: &Value) -> Vec<String> {
    let mut found = Vec::new();
    collect_unknown(schema, "", &mut found);
    found
}

fn collect_unknown(schema: &Value, path: &str, found: &mut Vec<String>) {
    for (keyword, value) in schema.as_object().into_iter().flatten() {
        let path = pointer(path, keyword);
        let name = keyword.as_str();
        if ONE.contains(&name) {
            collect_unknown(value, &path, found);
        } else if LIST.contains(&name) {
            for (i, schema) in value.as_array().into_iter().flatten().enumerate() {
                collect_unknown(schema, &format!("{path}/{i}"), found);
            }
        } else if MAP.contains(&name) {
            for (name, schema) in value.as_object().into_iter().flatten() {
                collect_unknown(schema, &pointer(&path, name), found);
            }
        } else if !PLAIN.contains(&name) {
            found.push(path);
        }
    }
}

/// `schema` with every `$ref` at its top followed. The result can still be a reference if
/// it leads nowhere or in a circle.
pub fn resolve<'a>(root: &'a Value, mut schema: &'a Value) -> &'a Value {
    // A chain without a repetition cannot be longer than the list of definitions.
    let definitions = root["$defs"].as_object().map_or(0, Map::len);
    for _ in 0..definitions {
        match target(root, schema) {
            Some(next) => schema = next,
            None => break,
        }
    }
    schema
}

fn target<'a>(root: &'a Value, schema: &Value) -> Option<&'a Value> {
    root.pointer(schema["$ref"].as_str()?.strip_prefix('#')?)
}

/// The place in the input. It becomes text only for an error, because a mesh has
/// very many places.
enum At<'a> {
    Root,
    Field(&'a At<'a>, &'a str),
    Item(&'a At<'a>, usize),
}

impl At<'_> {
    fn path(&self) -> String {
        match self {
            At::Root => String::new(),
            At::Field(parent, name) => pointer(&parent.path(), name),
            At::Item(parent, index) => format!("{}/{index}", parent.path()),
        }
    }

    fn invalid(&self, message: impl Into<String>) -> Error {
        Error::new(Code::InputInvalid, self.path(), message)
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// The names in the keyword `type`. Empty if the schema permits every type.
pub fn types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(name)) => vec![name],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn has_type(schema: &Value, value: &Value) -> bool {
    let (types, actual) = (types(schema), type_name(value));
    types.is_empty() || types.contains(&actual) || actual == "integer" && types.contains(&"number")
}

/// Whether the Rust type behind an integer format holds the number.
fn fits(number: &Number, format: &str) -> bool {
    let (min, max) = match format {
        "uint" | "uint64" => (0, i128::from(u64::MAX)),
        "uint32" => (0, i128::from(u32::MAX)),
        "uint16" => (0, i128::from(u16::MAX)),
        "uint8" => (0, i128::from(u8::MAX)),
        "int" | "int64" => (i128::from(i64::MIN), i128::from(i64::MAX)),
        "int32" => (i128::from(i32::MIN), i128::from(i32::MAX)),
        "int16" => (i128::from(i16::MIN), i128::from(i16::MAX)),
        "int8" => (i128::from(i8::MIN), i128::from(i8::MAX)),
        _ => return true,
    };
    let number = number
        .as_i64()
        .map(i128::from)
        .or(number.as_u64().map(i128::from));
    number.is_none_or(|n| (min..=max).contains(&n))
}

struct Check<'a> {
    root: &'a Value,
}

impl<'a> Check<'a> {
    /// `open` has the references that lead to this place without a step into the value.
    /// One that comes again would come forever.
    fn value(
        &self,
        schema: &'a Value,
        value: &Value,
        at: &At,
        open: &mut Vec<&'a str>,
    ) -> Result<()> {
        let map = match schema {
            Value::Bool(true) => return Ok(()),
            Value::Object(map) => map,
            _ => return Err(at.invalid("no value is permitted here")),
        };
        if !has_type(schema, value) {
            let expected = types(schema).join(" or ");
            return Err(at.invalid(format!("needs {expected}, not {}", type_name(value))));
        }
        let schema = map;
        if let Some(reference) = schema.get("$ref") {
            let name = reference.as_str().unwrap_or_default();
            let target = name.strip_prefix('#').and_then(|p| self.root.pointer(p));
            let Some(target) = target.filter(|_| !open.contains(&name)) else {
                return Err(at.invalid(format!("the schema has the unusable reference {name:?}")));
            };
            open.push(name);
            let result = self.value(target, value, at, open);
            open.pop();
            result?;
        }
        let permitted = match (schema.get("const"), schema.get("enum")) {
            (Some(only), _) => Some(std::slice::from_ref(only)),
            (None, Some(Value::Array(values))) => Some(values.as_slice()),
            _ => None,
        };
        if let Some(permitted) = permitted.filter(|permitted| !permitted.contains(value)) {
            return Err(not_permitted(
                &permitted.iter().collect::<Vec<_>>(),
                value,
                at,
            ));
        }
        match value {
            Value::Object(fields) => self.object(schema, fields, at)?,
            Value::Array(items) => self.array(schema, items, at)?,
            Value::Number(number) => limits(schema, number, at)?,
            Value::String(text) => length(schema, text.chars().count(), "Length", at)?,
            Value::Null | Value::Bool(_) => {}
        }
        for part in schemas(schema, "allOf") {
            self.value(part, value, at, open)?;
        }
        for keyword in ["anyOf", "oneOf"] {
            if schema.contains_key(keyword) {
                self.variants(schemas(schema, keyword), keyword, value, at, open)?;
            }
        }
        Ok(())
    }

    fn object(
        &self,
        schema: &'a Map<String, Value>,
        fields: &Map<String, Value>,
        at: &At,
    ) -> Result<()> {
        let properties = schema.get("properties").and_then(Value::as_object);
        let others = schema.get("additionalProperties");
        // An unknown field first: it is often the missing one with a wrong letter.
        for (name, value) in fields {
            let at = At::Field(at, name);
            if let Some(property) = properties.and_then(|p| p.get(name)) {
                self.value(property, value, &at, &mut Vec::new())?;
            } else if others == Some(&Value::Bool(false)) {
                let known = properties.into_iter().flat_map(Map::keys);
                let message = format!("there is no field {}", quoted(name));
                return Err(Error::new(Code::InputUnknownField, at.path(), message)
                    .hint(did_you_mean(name, known.map(String::as_str))));
            } else if let Some(others) = others {
                self.value(others, value, &at, &mut Vec::new())?;
            }
        }
        let required = schema.get("required").and_then(Value::as_array);
        for name in required.into_iter().flatten().filter_map(Value::as_str) {
            if !fields.contains_key(name) {
                return Err(At::Field(at, name).invalid(format!("the field {name:?} is missing")));
            }
        }
        Ok(())
    }

    fn array(&self, schema: &'a Map<String, Value>, items: &[Value], at: &At) -> Result<()> {
        length(schema, items.len(), "Items", at)?;
        let first = schemas(schema, "prefixItems");
        for (i, item) in items.iter().enumerate() {
            if let Some(schema) = first.get(i).or(schema.get("items")) {
                self.value(schema, item, &At::Item(at, i), &mut Vec::new())?;
            }
        }
        if schema.get("uniqueItems") == Some(&Value::Bool(true)) {
            // As text, because a list can be long and JSON values have no order.
            let mut seen = std::collections::BTreeSet::new();
            if !items.iter().all(|item| seen.insert(item.to_string())) {
                return Err(at.invalid("an item stands twice in the list"));
            }
        }
        Ok(())
    }

    /// The value has to fit one of the schemas. If it fits none, the error is that of the
    /// variant that the caller meant.
    fn variants(
        &self,
        variants: &'a [Value],
        keyword: &str,
        value: &Value,
        at: &At,
        open: &mut Vec<&'a str>,
    ) -> Result<()> {
        let mut errors = Vec::new();
        for variant in variants {
            match self.value(variant, value, at, open) {
                Ok(()) if keyword == "anyOf" => return Ok(()),
                Ok(()) => {}
                Err(error) => errors.push((resolve(self.root, variant), error)),
            }
        }
        match variants.len() - errors.len() {
            0 => {}
            1 => return Ok(()),
            _ => return Err(at.invalid("the value fits more than one form")),
        }
        if errors
            .iter()
            .all(|(variant, _)| variant.get("const").is_some())
        {
            let permitted: Vec<_> = errors
                .iter()
                .map(|(variant, _)| &variant["const"])
                .collect();
            return Err(not_permitted(&permitted, value, at));
        }
        if value.is_object() {
            if let Some(error) = tagged(&errors, value, at) {
                return Err(error);
            }
        }
        let mut meant = errors
            .iter()
            .filter(|(variant, _)| has_type(variant, value));
        match (meant.next(), meant.next()) {
            (Some((_, error)), None) => Err(error.clone()),
            // A list of variants has no type itself, so prefer the error that is deeper.
            _ => Err(errors
                .into_iter()
                .map(|(_, error)| error)
                .find(|error| error.path != at.path())
                .unwrap_or_else(|| at.invalid("the value fits none of the permitted forms"))),
        }
    }
}

/// The error for an object whose variant is selected by a field with a fixed value,
/// for example `kind`.
fn tagged(errors: &[(&Value, Error)], value: &Value, at: &At) -> Option<Error> {
    let mut tags = Vec::new();
    for (variant, error) in errors {
        let properties = variant["properties"].as_object().into_iter().flatten();
        let mut fixed = properties
            .filter_map(|(name, property)| Some((name, property.get("const")?)))
            .peekable();
        if let Some((name, only)) = fixed.peek() {
            tags.push((name.as_str(), *only));
            if fixed.all(|(name, only)| value.get(name) == Some(only)) {
                return Some(error.clone());
            }
        }
    }
    let (name, _) = *tags.first()?;
    let permitted: Vec<_> = tags
        .iter()
        .filter(|(other, _)| *other == name)
        .map(|(_, only)| *only)
        .collect();
    let at = At::Field(at, name);
    Some(match value.get(name) {
        Some(value) => not_permitted(&permitted, value, &at),
        None => at.invalid(format!("the field {name:?} is missing")),
    })
}

fn not_permitted(permitted: &[&Value], value: &Value, at: &At) -> Error {
    let list: Vec<_> = permitted.iter().map(|value| value.to_string()).collect();
    let error = at.invalid(format!("needs {}", list.join(" or ")));
    let names = permitted.iter().filter_map(|value| value.as_str());
    error.hint(
        value
            .as_str()
            .map_or(String::new(), |v| did_you_mean(v, names)),
    )
}

fn schemas<'a>(schema: &'a Map<String, Value>, keyword: &str) -> &'a [Value] {
    schema
        .get(keyword)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// `minItems` and `maxItems`, or `minLength` and `maxLength`.
fn length(schema: &Map<String, Value>, length: usize, unit: &str, at: &At) -> Result<()> {
    let limit = |side: &str| schema.get(&format!("{side}{unit}")).and_then(Value::as_u64);
    let (min, max) = (limit("min"), limit("max"));
    let things = if unit == "Items" {
        "items"
    } else {
        "characters"
    };
    let length = length as u64;
    match (min, max) {
        (Some(min), Some(max)) if min == max && length != min => {
            Err(at.invalid(format!("needs exactly {min} {things}, not {length}")))
        }
        (Some(min), _) if length < min => {
            Err(at.invalid(format!("needs at least {min} {things}, not {length}")))
        }
        (_, Some(max)) if length > max => {
            Err(at.invalid(format!("needs at most {max} {things}, not {length}")))
        }
        _ => Ok(()),
    }
}

fn limits(schema: &Map<String, Value>, number: &Number, at: &At) -> Result<()> {
    let value = number.as_f64().unwrap_or(f64::NAN);
    type Rule = (&'static str, &'static str, fn(&f64, &f64) -> bool);
    const RULES: [Rule; 4] = [
        ("minimum", "at least", f64::ge),
        ("maximum", "at most", f64::le),
        ("exclusiveMinimum", "above", f64::gt),
        ("exclusiveMaximum", "below", f64::lt),
    ];
    for (keyword, words, accepts) in RULES {
        if let Some(limit) = schema.get(keyword) {
            if !limit.as_f64().is_some_and(|limit| accepts(&value, &limit)) {
                return Err(at.invalid(format!("needs a number {words} {limit}, not {number}")));
            }
        }
    }
    let format = schema.get("format").and_then(Value::as_str);
    if format.is_some_and(|format| !fits(number, format)) {
        return Err(at.invalid(format!("the whole number {number} is out of range")));
    }
    Ok(())
}
