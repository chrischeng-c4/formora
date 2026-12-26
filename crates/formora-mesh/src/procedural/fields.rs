//! Per-element field expression representation and deterministic evaluation.
use super::noise;
use crate::uv::math::{add3, cross3, dot3, norm3, normalize3, sub3};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Runtime scalar/vector/string value used for constants and per-element field evaluation.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Float(f64),
    Int(i64),
    Bool(bool),
    Vec3([f64; 3]),
    String(String),
}

impl FieldValue {
    pub fn as_f64(&self) -> f64 {
        match self {
            Self::Float(v) => *v,
            Self::Int(v) => *v as f64,
            Self::Bool(v) => {
                if *v {
                    1.0
                } else {
                    0.0
                }
            }
            Self::Vec3(v) => v[0],
            Self::String(_) => 0.0,
        }
    }

    pub fn as_i64(&self) -> i64 {
        match self {
            Self::Int(v) => *v,
            Self::Float(v) => *v as i64,
            Self::Bool(v) => i64::from(*v),
            Self::Vec3(_) | Self::String(_) => 0,
        }
    }

    pub fn as_bool(&self) -> bool {
        match self {
            Self::Bool(v) => *v,
            Self::Int(v) => *v != 0,
            Self::Float(v) => *v != 0.0,
            Self::Vec3(_) | Self::String(_) => false,
        }
    }

    pub fn as_vec3(&self) -> [f64; 3] {
        match self {
            Self::Vec3(v) => *v,
            Self::Float(v) => [*v, *v, *v],
            Self::Int(v) => {
                let f = *v as f64;
                [f, f, f]
            }
            Self::Bool(_) | Self::String(_) => [0.0, 0.0, 0.0],
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::String(s) => s.as_str(),
            _ => "",
        }
    }
}

/// Lazy expression tree evaluated for each element of a geometry domain.
#[derive(Debug, Clone)]
pub enum FieldExpr {
    Const(FieldValue),
    Position,
    Normal,
    Index,
    NamedAttribute {
        name: String,
    },
    Math {
        op: String,
        a: Box<FieldExpr>,
        b: Box<FieldExpr>,
    },
    VectorMath {
        op: String,
        a: Box<FieldExpr>,
        b: Box<FieldExpr>,
        scale: Box<FieldExpr>,
        output_scalar: bool,
    },
    CombineXyz {
        x: Box<FieldExpr>,
        y: Box<FieldExpr>,
        z: Box<FieldExpr>,
    },
    SeparateXyz {
        vector: Box<FieldExpr>,
        axis: usize,
    },
    RandomValue {
        min: Box<FieldExpr>,
        max: Box<FieldExpr>,
        seed: Box<FieldExpr>,
        id: Box<FieldExpr>,
    },
    NoiseTexture {
        vector: Option<Box<FieldExpr>>,
        scale: Box<FieldExpr>,
        detail: Box<FieldExpr>,
        seed: Box<FieldExpr>,
    },
    Compare {
        op: String,
        a: Box<FieldExpr>,
        b: Box<FieldExpr>,
        epsilon: Box<FieldExpr>,
    },
    Switch {
        cond: Box<FieldExpr>,
        when_false: Box<FieldExpr>,
        when_true: Box<FieldExpr>,
    },
}

/// Single element's geometric context during field evaluation.
pub struct ElementCtx<'a> {
    pub index: usize,
    pub position: [f64; 3],
    pub normal: [f64; 3],
    pub attrs: &'a BTreeMap<String, Vec<FieldValue>>,
}

impl FieldExpr {
    /// Evaluates this expression at a constant context (used for scalar node parameters).
    pub fn eval_constant(&self) -> Result<FieldValue> {
        let empty = BTreeMap::new();
        let ctx = ElementCtx {
            index: 0,
            position: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            attrs: &empty,
        };
        self.eval(&ctx)
    }

    pub fn eval(&self, ctx: &ElementCtx<'_>) -> Result<FieldValue> {
        match self {
            Self::Const(v) => Ok(v.clone()),
            Self::Position => Ok(FieldValue::Vec3(ctx.position)),
            Self::Normal => Ok(FieldValue::Vec3(ctx.normal)),
            Self::Index => Ok(FieldValue::Int(ctx.index as i64)),
            Self::NamedAttribute { name } => {
                if let Some(values) = ctx.attrs.get(name) {
                    if let Some(v) = values.get(ctx.index) {
                        return Ok(v.clone());
                    }
                }
                Ok(FieldValue::Float(0.0))
            }
            Self::Math { op, a, b } => {
                let va = a.eval(ctx)?.as_f64();
                let vb = b.eval(ctx)?.as_f64();
                let out = match op.as_str() {
                    "add" => va + vb,
                    "sub" | "subtract" => va - vb,
                    "mul" | "multiply" => va * vb,
                    "div" | "divide" => {
                        if vb == 0.0 {
                            0.0
                        } else {
                            va / vb
                        }
                    }
                    "pow" | "power" => libm::pow(va, vb),
                    "sin" | "sine" => libm::sin(va),
                    "cos" | "cosine" => libm::cos(va),
                    "tan" | "tangent" => libm::tan(va),
                    "sqrt" => {
                        if va < 0.0 {
                            0.0
                        } else {
                            libm::sqrt(va)
                        }
                    }
                    "abs" | "absolute" => libm::fabs(va),
                    "floor" => libm::floor(va),
                    "ceil" => libm::ceil(va),
                    "min" | "minimum" => va.min(vb),
                    "max" | "maximum" => va.max(vb),
                    "mod" | "modulo" => {
                        if vb == 0.0 {
                            0.0
                        } else {
                            libm::fmod(va, vb)
                        }
                    }
                    other => {
                        return Err(Error::new(
                            Code::ProceduralInvalidGraph,
                            "/inputs/operation",
                            format!("unknown math operation {other:?}"),
                        ));
                    }
                };
                if !out.is_finite() {
                    return Err(Error::new(
                        Code::ProceduralInvalidGraph,
                        "",
                        format!("math operation {op:?} produced a non-finite value"),
                    ));
                }
                Ok(FieldValue::Float(out))
            }
            Self::VectorMath {
                op,
                a,
                b,
                scale,
                output_scalar,
            } => {
                let va = a.eval(ctx)?.as_vec3();
                let vb = b.eval(ctx)?.as_vec3();
                let vs = scale.eval(ctx)?.as_f64();
                let (vec_out, scalar_out) = match op.as_str() {
                    "add" => (add3(va, vb), 0.0),
                    "sub" | "subtract" => (sub3(va, vb), 0.0),
                    "scale" => ([va[0] * vs, va[1] * vs, va[2] * vs], 0.0),
                    "normalize" => (normalize3(va).unwrap_or([0.0, 0.0, 0.0]), 0.0),
                    "dot" | "dot_product" => ([0.0, 0.0, 0.0], dot3(va, vb)),
                    "cross" | "cross_product" => (cross3(va, vb), 0.0),
                    "length" => ([0.0, 0.0, 0.0], norm3(va)),
                    "distance" => ([0.0, 0.0, 0.0], norm3(sub3(va, vb))),
                    other => {
                        return Err(Error::new(
                            Code::ProceduralInvalidGraph,
                            "/inputs/operation",
                            format!("unknown vector_math operation {other:?}"),
                        ));
                    }
                };
                if *output_scalar {
                    Ok(FieldValue::Float(scalar_out))
                } else {
                    Ok(FieldValue::Vec3(vec_out))
                }
            }
            Self::CombineXyz { x, y, z } => Ok(FieldValue::Vec3([
                x.eval(ctx)?.as_f64(),
                y.eval(ctx)?.as_f64(),
                z.eval(ctx)?.as_f64(),
            ])),
            Self::SeparateXyz { vector, axis } => {
                let v = vector.eval(ctx)?.as_vec3();
                Ok(FieldValue::Float(v[*axis]))
            }
            Self::RandomValue { min, max, seed, id } => {
                let lo = min.eval(ctx)?.as_f64();
                let hi = max.eval(ctx)?.as_f64();
                let s = seed.eval(ctx)?.as_i64() as u64;
                let id_val = id.eval(ctx)?.as_i64() as u64;
                let t = noise::random_unit_f64(s, id_val, ctx.index as u64, 0);
                Ok(FieldValue::Float(lo + (hi - lo) * t))
            }
            Self::NoiseTexture {
                vector,
                scale,
                detail,
                seed,
            } => {
                let p = match vector {
                    Some(expr) => expr.eval(ctx)?.as_vec3(),
                    None => ctx.position,
                };
                let sc = scale.eval(ctx)?.as_f64();
                let dt = detail.eval(ctx)?.as_i64().max(1) as u32;
                let s = seed.eval(ctx)?.as_i64() as u64;
                Ok(FieldValue::Float(noise::fbm_noise_3d(p, sc, dt, s)))
            }
            Self::Compare { op, a, b, epsilon } => {
                let va = a.eval(ctx)?.as_f64();
                let vb = b.eval(ctx)?.as_f64();
                let eps = epsilon.eval(ctx)?.as_f64().abs();
                let out = match op.as_str() {
                    "less_than" => va < vb,
                    "less_equal" => va <= vb,
                    "greater_than" => va > vb,
                    "greater_equal" => va >= vb,
                    "equal" => (va - vb).abs() <= eps,
                    "not_equal" => (va - vb).abs() > eps,
                    other => {
                        return Err(Error::new(
                            Code::ProceduralInvalidGraph,
                            "/inputs/operation",
                            format!("unknown compare operation {other:?}"),
                        ));
                    }
                };
                Ok(FieldValue::Bool(out))
            }
            Self::Switch {
                cond,
                when_false,
                when_true,
            } => {
                if cond.eval(ctx)?.as_bool() {
                    when_true.eval(ctx)
                } else {
                    when_false.eval(ctx)
                }
            }
        }
    }
}
