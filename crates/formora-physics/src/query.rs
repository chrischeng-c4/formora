use crate::{Result, Shape, World};

/// What a query sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// A collider counts when `layers & mask != 0`.
    pub mask: u32,
    /// Body IDs.
    pub exclude: Vec<String>,
    pub sensors: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            mask: u32::MAX,
            exclude: Vec::new(),
            sensors: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub distance: f64,
    pub point: [f64; 3],
    pub normal: [f64; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct PointHit {
    pub id: String,
    pub point: [f64; 3],
    pub distance: f64,
}

impl World {
    pub fn raycast(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        max_distance: f64,
        filter: &Filter,
    ) -> Result<Option<Hit>> {
        todo!()
    }

    pub fn raycast_all(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        max_distance: f64,
        filter: &Filter,
    ) -> Result<Vec<Hit>> {
        todo!()
    }

    pub fn shapecast(
        &self,
        shape: &Shape,
        rotation: [f64; 4],
        from: [f64; 3],
        to: [f64; 3],
        filter: &Filter,
    ) -> Result<Option<Hit>> {
        todo!()
    }

    pub fn overlap(
        &self,
        shape: &Shape,
        position: [f64; 3],
        rotation: [f64; 4],
        filter: &Filter,
    ) -> Result<Vec<String>> {
        todo!()
    }

    pub fn closest_point(
        &self,
        point: [f64; 3],
        max_distance: f64,
        filter: &Filter,
    ) -> Result<Option<PointHit>> {
        todo!()
    }
}
