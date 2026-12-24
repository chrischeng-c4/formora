use crate::{Body, Field, Joint, Result, WorldDesc};

/// A running simulation.
#[derive(Debug)]
pub struct World {}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyState {
    pub position: [f64; 3],
    pub rotation: [f64; 4],
    pub linear_velocity: [f64; 3],
    pub angular_velocity: [f64; 3],
    pub asleep: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventKind {
    ContactStarted,
    ContactEnded,
    SensorEntered,
    SensorExited,
}

/// For a sensor, `a` has the sensor. Else `a` is before `b`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Event {
    pub a: String,
    pub b: String,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Contact {
    pub a: String,
    pub b: String,
    pub point: [f64; 3],
    /// From `a` to `b`.
    pub normal: [f64; 3],
}

impl World {
    pub fn new(desc: &WorldDesc) -> Result<Self> {
        todo!()
    }

    pub fn add_body(&mut self, body: &Body) -> Result<()> {
        todo!()
    }

    pub fn remove_body(&mut self, id: &str) -> Result<()> {
        todo!()
    }

    pub fn add_joint(&mut self, joint: &Joint) -> Result<()> {
        todo!()
    }

    pub fn remove_joint(&mut self, id: &str) -> Result<()> {
        todo!()
    }

    pub fn set_field(&mut self, field: &Field) -> Result<()> {
        todo!()
    }

    pub fn remove_field(&mut self, id: &str) -> Result<()> {
        todo!()
    }

    pub fn teleport(&mut self, id: &str, position: [f64; 3], rotation: [f64; 4]) -> Result<()> {
        todo!()
    }

    pub fn set_velocity(&mut self, id: &str, linear: [f64; 3], angular: [f64; 3]) -> Result<()> {
        todo!()
    }

    pub fn apply_impulse(
        &mut self,
        id: &str,
        impulse: [f64; 3],
        point: Option<[f64; 3]>,
    ) -> Result<()> {
        todo!()
    }

    pub fn set_kinematic_target(
        &mut self,
        id: &str,
        position: [f64; 3],
        rotation: [f64; 4],
    ) -> Result<()> {
        todo!()
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        todo!()
    }

    /// One fixed step. Returns its events, sorted.
    pub fn step(&mut self) -> Result<Vec<Event>> {
        todo!()
    }

    pub fn state(&self, id: &str) -> Result<BodyState> {
        todo!()
    }

    /// All bodies in the order of their IDs.
    pub fn states(&self) -> impl Iterator<Item = (&str, BodyState)> {
        todo!() as std::iter::Empty<_>
    }

    pub fn contacts(&self) -> Vec<Contact> {
        todo!()
    }

    pub fn snapshot(&self) -> Result<Vec<u8>> {
        todo!()
    }

    pub fn restore(bytes: &[u8]) -> Result<Self> {
        todo!()
    }
}
