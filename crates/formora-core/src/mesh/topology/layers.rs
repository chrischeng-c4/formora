//! Named values of the elements, one array for each layer.
use super::ids::Ids;
use super::*;
use std::collections::BTreeMap;
use std::sync::Arc;

pub type Layers = BTreeMap<String, (Domain, Column)>;

/// The values of one layer, by place.
#[derive(Debug, Clone)]
pub enum Column {
    Bool(Vec<bool>),
    I64(Vec<i64>),
    F64(Vec<[f64; 1]>),
    Vec2(Vec<[f64; 2]>),
    Vec3(Vec<[f64; 3]>),
    Vec4(Vec<[f64; 4]>),
    String(Texts),
}

/// Runs the same code for the array of every type except the texts.
macro_rules! each {
    ($column:expr, $values:ident => $plain:expr, $texts:ident => $text:expr) => {
        match $column {
            Column::Bool($values) => $plain,
            Column::I64($values) => $plain,
            Column::F64($values) => $plain,
            Column::Vec2($values) => $plain,
            Column::Vec3($values) => $plain,
            Column::Vec4($values) => $plain,
            Column::String($texts) => $text,
        }
    };
}

/// Texts, each different one stored once. Number 0 is the empty text.
#[derive(Debug, Clone)]
pub struct Texts {
    pub places: Vec<u32>,
    /// With the number of places that use it.
    table: Vec<(Arc<str>, u32)>,
    numbers: BTreeMap<Arc<str>, u32>,
    /// Numbers in the table that no place uses.
    free: Vec<u32>,
}

impl Texts {
    pub fn new(places: usize) -> Self {
        let empty: Arc<str> = "".into();
        Self {
            places: vec![0; places],
            table: vec![(empty.clone(), 0)],
            numbers: BTreeMap::from([(empty, 0)]),
            free: Vec::new(),
        }
    }

    pub fn text(&self, number: u32) -> &str {
        &self.table[number as usize].0
    }

    pub fn number(&mut self, text: &str) -> u32 {
        if let Some(number) = self.numbers.get(text) {
            return *number;
        }
        let entry: (Arc<str>, u32) = (text.into(), 0);
        let number = self.free.pop().unwrap_or(self.table.len() as u32);
        self.numbers.insert(entry.0.clone(), number);
        match self.table.get_mut(number as usize) {
            Some(place) => *place = entry,
            None => self.table.push(entry),
        }
        number
    }

    pub fn set(&mut self, place: usize, number: u32) {
        let old = std::mem::replace(&mut self.places[place], number);
        if old == number {
            return;
        }
        if number != 0 {
            self.table[number as usize].1 += 1;
        }
        if old != 0 {
            let (text, uses) = &mut self.table[old as usize];
            *uses -= 1;
            if *uses == 0 {
                self.numbers.remove(text);
                *text = "".into();
                self.free.push(old);
            }
        }
    }
}

impl Column {
    pub fn new(kind: AttributeType, places: usize) -> Self {
        match kind {
            AttributeType::Bool => Self::Bool(vec![false; places]),
            AttributeType::I64 => Self::I64(vec![0; places]),
            AttributeType::F64 => Self::F64(vec![[0.]; places]),
            AttributeType::Vec2 => Self::Vec2(vec![[0.; 2]; places]),
            AttributeType::Vec3 => Self::Vec3(vec![[0.; 3]; places]),
            AttributeType::Vec4 => Self::Vec4(vec![[0.; 4]; places]),
            AttributeType::String => Self::String(Texts::new(places)),
        }
    }

    pub fn kind(&self) -> AttributeType {
        match self {
            Self::Bool(_) => AttributeType::Bool,
            Self::I64(_) => AttributeType::I64,
            Self::F64(_) => AttributeType::F64,
            Self::Vec2(_) => AttributeType::Vec2,
            Self::Vec3(_) => AttributeType::Vec3,
            Self::Vec4(_) => AttributeType::Vec4,
            Self::String(_) => AttributeType::String,
        }
    }

    fn get(&self, place: usize) -> Value {
        match self {
            Self::Bool(values) => Value::Bool(values[place]),
            Self::I64(values) => Value::I64(values[place]),
            Self::F64(values) => Value::F64(values[place][0]),
            Self::Vec2(values) => Value::Vec2(values[place]),
            Self::Vec3(values) => Value::Vec3(values[place]),
            Self::Vec4(values) => Value::Vec4(values[place]),
            Self::String(texts) => Value::String(texts.text(texts.places[place]).into()),
        }
    }

    /// False when the value has another type.
    fn set(&mut self, place: usize, value: &Value) -> bool {
        match (self, value) {
            (Self::Bool(values), Value::Bool(value)) => values[place] = *value,
            (Self::I64(values), Value::I64(value)) => values[place] = *value,
            (Self::F64(values), Value::F64(value)) => values[place] = [*value],
            (Self::Vec2(values), Value::Vec2(value)) => values[place] = *value,
            (Self::Vec3(values), Value::Vec3(value)) => values[place] = *value,
            (Self::Vec4(values), Value::Vec4(value)) => values[place] = *value,
            (Self::String(texts), Value::String(value)) => {
                let number = texts.number(value);
                texts.set(place, number);
            }
            _ => return false,
        }
        true
    }

    fn push_default(&mut self) {
        each!(self, values => values.push(Default::default()), texts => texts.places.push(0));
    }

    fn reset(&mut self, place: usize) {
        each!(self, values => values[place] = Default::default(), texts => texts.set(place, 0));
    }

    fn copy(&mut self, from: usize, to: usize) {
        each!(self, values => values[to] = values[from], texts => texts.set(to, texts.places[from]));
    }

    /// `smallest` is the source with the smallest ID.
    fn mix(&mut self, target: usize, sources: &[(u32, f64)], smallest: usize) {
        match self {
            Self::Bool(_) | Self::I64(_) | Self::String(_) => self.copy(smallest, target),
            Self::F64(values) => values[target] = mean(values, sources),
            Self::Vec2(values) => values[target] = mean(values, sources),
            Self::Vec3(values) => values[target] = mean(values, sources),
            Self::Vec4(values) => values[target] = mean(values, sources),
        }
    }
}

/// The weighted mean of some items. Each component stays between those of the sources, so that
/// rounding cannot change equal values or leave the finite numbers. At least one weight must
/// be more than 0.
pub fn mean<const N: usize>(values: &[[f64; N]], sources: &[(u32, f64)]) -> [f64; N] {
    let used = || sources.iter().filter(|(_, weight)| *weight > 0.);
    let sum = |scale: f64| used().map(|(_, weight)| weight * scale).sum::<f64>();
    // A power of two does not round large weights.
    let small = f64::from_bits((1023 - 64) << 52);
    let scale = if sum(1.).is_finite() { 1. } else { small };
    let total = sum(scale);
    std::array::from_fn(|k| {
        let mut parts = used().map(|(slot, weight)| (values[*slot as usize][k], weight * scale));
        let (first, weight) = parts.next().expect("a source with a weight");
        let (mut low, mut high, mut result) = (first, first, first * (weight / total));
        for (value, weight) in parts {
            // Not `f64::min`: which zero it returns for 0 and -0 depends on the platform.
            low = if value < low { value } else { low };
            high = if value > high { value } else { high };
            result += value * (weight / total);
        }
        if result < low {
            low
        } else if result > high {
            high
        } else {
            result
        }
    })
}

/// Checks a value for [`Mesh::set_value`].
fn check_value(value: &Value) -> Result<()> {
    let numbers: &[f64] = match value {
        Value::F64(number) => &[*number],
        Value::Vec2(numbers) => numbers,
        Value::Vec3(numbers) => numbers,
        Value::Vec4(numbers) => numbers,
        Value::String(text) if text.len() > MAX_TEXT => {
            let message = format!("a text has {} bytes, the limit is {MAX_TEXT}", text.len());
            return fail(ErrorCode::InvalidValue, message);
        }
        Value::Bool(_) | Value::I64(_) | Value::String(_) => &[],
    };
    if numbers.iter().all(|n| n.is_finite()) {
        return Ok(());
    }
    fail(ErrorCode::InvalidValue, "a value must be finite")
}

/// Named layers. A layer has a value for every element of its domain.
impl Mesh {
    /// In name order.
    pub fn layers(&self) -> Vec<Layer> {
        let layer = |(name, (domain, column)): (&String, &(Domain, Column))| Layer {
            name: name.clone(),
            domain: *domain,
            kind: column.kind(),
        };
        self.layers.iter().map(layer).collect()
    }

    /// The values are false, 0 or the empty text.
    pub fn add_layer(&mut self, name: &str, domain: Domain, kind: AttributeType) -> Result<()> {
        self.insert_layer(name, domain, Column::new(kind, self.places(domain)))
    }

    pub(super) fn insert_layer(
        &mut self,
        name: &str,
        domain: Domain,
        column: Column,
    ) -> Result<()> {
        if !(1..=MAX_LAYER_NAME).contains(&name.len()) {
            return fail(
                ErrorCode::InvalidValue,
                format!(
                    "layer {}: a name has 1 to {MAX_LAYER_NAME} bytes",
                    short(name)
                ),
            );
        }
        if self.layers.contains_key(name) {
            let message = format!("the mesh already has a layer {}", short(name));
            return fail(ErrorCode::AttributeExists, message);
        }
        if self.layers.len() >= MAX_LAYERS {
            let message = format!("a mesh has at most {MAX_LAYERS} layers");
            return fail(ErrorCode::LimitExceeded, message);
        }
        self.layers.insert(name.into(), (domain, column));
        Ok(())
    }

    pub fn remove_layer(&mut self, name: &str) -> Result<()> {
        match self.layers.remove(name) {
            Some(_) => Ok(()),
            None => no_layer(name),
        }
    }

    pub fn value(&self, layer: &str, element: impl Into<Element>) -> Result<Value> {
        let element = element.into();
        self.check_layer(layer, element)?;
        Ok(self.layers[layer].1.get(element.slot() as usize))
    }

    pub fn set_value(
        &mut self,
        layer: &str,
        element: impl Into<Element>,
        value: Value,
    ) -> Result<()> {
        let element = element.into();
        self.check_layer(layer, element)?;
        check_value(&value)?;
        let (_, column) = self.layers.get_mut(layer).expect("checked before");
        if column.set(element.slot() as usize, &value) {
            return Ok(());
        }
        let message = format!(
            "layer {} has values of type {:?}",
            short(layer),
            column.kind()
        );
        fail(ErrorCode::AttributeMismatch, message)
    }

    /// The layer exists, and so does the element of its domain.
    fn check_layer(&self, name: &str, element: Element) -> Result<()> {
        let Some((domain, _)) = self.layers.get(name) else {
            return no_layer(name);
        };
        if *domain != element.domain() {
            let [has, given] = [*domain, element.domain()].map(Domain::name);
            return fail(
                ErrorCode::AttributeMismatch,
                format!("layer {} has {has} values, not {given} values", short(name)),
            );
        }
        self.check(element)
    }

    /// Sets all layers of `target` from weighted elements of the same domain. Positions stay.
    pub fn blend<E: Into<Element> + Copy>(
        &mut self,
        target: E,
        sources: &[(E, f64)],
    ) -> Result<()> {
        let target = target.into();
        self.check(target)?;
        let mut slots = Vec::with_capacity(sources.len());
        for (source, weight) in sources {
            let source = (*source).into();
            self.check(source)?;
            if source.domain() != target.domain() {
                let [to, from] = [target, source].map(|e| e.domain().name());
                let message = format!("a {to} cannot take the values of a {from}");
                return fail(ErrorCode::AttributeMismatch, message);
            }
            if !(weight.is_finite() && *weight >= 0.) {
                let message = format!("weight {weight} must be finite and not negative");
                return fail(ErrorCode::InvalidValue, message);
            }
            slots.push((source.slot(), *weight));
        }
        if slots.iter().all(|(_, weight)| *weight == 0.) {
            let message = "a source with a weight more than 0 is necessary";
            return fail(ErrorCode::InvalidValue, message);
        }
        self.mix(target.domain(), target.slot(), &slots);
        Ok(())
    }

    /// [`Mesh::blend`] with sources that are known to be good.
    pub(super) fn mix(&mut self, domain: Domain, target: u32, sources: &[(u32, f64)]) {
        let ids: &Ids = &self.ids[domain as usize];
        let smallest = sources
            .iter()
            .filter(|(_, weight)| *weight > 0.)
            .min_by_key(|(slot, _)| ids.get(*slot))
            .expect("a source with a weight")
            .0;
        for column in columns(&mut self.layers, domain) {
            column.mix(target as usize, sources, smallest as usize);
        }
    }

    pub(super) fn copy_values(&mut self, domain: Domain, from: u32, to: u32) {
        for column in columns(&mut self.layers, domain) {
            column.copy(from as usize, to as usize);
        }
    }

    /// Default values for an element that was just added.
    pub(super) fn grow_layers(&mut self, domain: Domain) {
        columns(&mut self.layers, domain).for_each(Column::push_default);
    }

    /// Nobody can read the values of a removed element, but its texts would stay in memory.
    pub(super) fn forget_values(&mut self, domain: Domain, slot: u32) {
        columns(&mut self.layers, domain).for_each(|column| column.reset(slot as usize));
    }
}

fn columns(layers: &mut Layers, domain: Domain) -> impl Iterator<Item = &mut Column> {
    layers
        .values_mut()
        .filter(move |(of, _)| *of == domain)
        .map(|(_, column)| column)
}

fn no_layer<T>(name: &str) -> Result<T> {
    let message = format!("the mesh has no layer {}", short(name));
    fail(ErrorCode::AttributeNotFound, message)
}
