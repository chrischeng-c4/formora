//! Exact arithmetic and Shewchuk-style adaptive geometric predicates in pure safe Rust.
//!
//! No `unsafe` code and no external arbitrary-precision crate dependencies.
//! Implements:
//! - Error-free floating-point transformations and expansion sign tests (`orient2d_f64`, `orient3d_f64`).
//! - Arbitrary-precision `BigUint`, `BigInt`, and normalized `BigRat`.
//! - Exact IEEE-754 `f64` <-> `BigRat` conversions (round-to-nearest-even back to `f64`).
//! - Exact 2D and 3D geometric predicates, canonical planes, and intersections.

use std::cmp::Ordering;
use std::ops::{Add, Div, Mul, Neg, Sub};

// ============================================================================
// Adaptive floating-point expansion predicates (error-free transformations)
// ============================================================================

const EPSILON: f64 = 1.110_223_024_625_156_5e-16; // 2^-53
const SPLITTER: f64 = 134_217_729.0; // 2^27 + 1
const CCW_ERR_BOUND_A: f64 = (3.0 + 16.0 * EPSILON) * EPSILON;
const O3D_ERR_BOUND_A: f64 = (7.0 + 56.0 * EPSILON) * EPSILON;

#[inline]
fn fast_two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let b_virt = x - a;
    let y = b - b_virt;
    (x, y)
}

#[inline]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let b_virt = x - a;
    let a_virt = x - b_virt;
    let b_round = b - b_virt;
    let a_round = a - a_virt;
    (x, a_round + b_round)
}

#[inline]
fn split(a: f64) -> (f64, f64) {
    let c = SPLITTER * a;
    let a_big = c - a;
    let a_hi = c - a_big;
    let a_lo = a - a_hi;
    (a_hi, a_lo)
}

#[inline]
fn two_product(a: f64, b: f64) -> (f64, f64) {
    let x = a * b;
    let (a_hi, a_lo) = split(a);
    let (b_hi, b_lo) = split(b);
    let err1 = x - (a_hi * b_hi);
    let err2 = err1 - (a_lo * b_hi);
    let err3 = err2 - (a_hi * b_lo);
    let y = (a_lo * b_lo) - err3;
    (x, y)
}

/// Adds scalar `b` to non-overlapping expansion `e`, returning a non-overlapping expansion.
pub fn grow_expansion(e: &[f64], b: f64) -> Vec<f64> {
    let mut h = Vec::with_capacity(e.len() + 1);
    let mut q = b;
    for &ei in e {
        let (q_new, hi) = two_sum(q, ei);
        q = q_new;
        if hi != 0.0 {
            h.push(hi);
        }
    }
    if q != 0.0 || h.is_empty() {
        h.push(q);
    }
    h
}

/// Sums two non-overlapping expansions using linear merge + grow.
pub fn expansion_sum(e: &[f64], f: &[f64]) -> Vec<f64> {
    let mut i = 0;
    let mut j = 0;
    let mut out = Vec::with_capacity(e.len() + f.len());
    let q = if e.is_empty() && f.is_empty() {
        return vec![0.0];
    } else if f.is_empty() || (!e.is_empty() && e[0].abs() < f[0].abs()) {
        let v = e[0];
        i = 1;
        v
    } else {
        let v = f[0];
        j = 1;
        v
    };
    let mut q_new = q;
    let mut has_prev = false;
    while i < e.len() || j < f.len() {
        let now = if j >= f.len() || (i < e.len() && e[i].abs() < f[j].abs()) {
            let v = e[i];
            i += 1;
            v
        } else {
            let v = f[j];
            j += 1;
            v
        };
        if !has_prev {
            let (s, hh) = fast_two_sum(now, q);
            q_new = s;
            if hh != 0.0 {
                out.push(hh);
            }
            has_prev = true;
        } else {
            let (s, hh) = two_sum(q_new, now);
            q_new = s;
            if hh != 0.0 {
                out.push(hh);
            }
        }
    }
    if q_new != 0.0 || out.is_empty() {
        out.push(q_new);
    }
    out
}

/// Scales non-overlapping expansion `e` by scalar `b`.
pub fn scale_expansion(e: &[f64], b: f64) -> Vec<f64> {
    if e.is_empty() || b == 0.0 {
        return vec![0.0];
    }
    let mut out = Vec::with_capacity(e.len() * 2);
    let (mut q, hh0) = two_product(e[0], b);
    if hh0 != 0.0 {
        out.push(hh0);
    }
    for &ei in &e[1..] {
        let (t1, t0) = two_product(ei, b);
        let (s1, h1) = two_sum(q, t0);
        if h1 != 0.0 {
            out.push(h1);
        }
        let (s2, h2) = fast_two_sum(t1, s1);
        q = s2;
        if h2 != 0.0 {
            out.push(h2);
        }
    }
    if q != 0.0 || out.is_empty() {
        out.push(q);
    }
    out
}

/// Exact sign of a non-overlapping expansion (`-1`, `0`, or `1`).
pub fn expansion_sign(e: &[f64]) -> i8 {
    for &v in e.iter().rev() {
        if v > 0.0 {
            return 1;
        }
        if v < 0.0 {
            return -1;
        }
    }
    0
}

fn orient2d_exact_f64(pa: [f64; 2], pb: [f64; 2], pc: [f64; 2]) -> i8 {
    let p0 = [
        BigRat::from_f64(pa[0]).unwrap_or_else(BigRat::zero),
        BigRat::from_f64(pa[1]).unwrap_or_else(BigRat::zero),
    ];
    let p1 = [
        BigRat::from_f64(pb[0]).unwrap_or_else(BigRat::zero),
        BigRat::from_f64(pb[1]).unwrap_or_else(BigRat::zero),
    ];
    let p2 = [
        BigRat::from_f64(pc[0]).unwrap_or_else(BigRat::zero),
        BigRat::from_f64(pc[1]).unwrap_or_else(BigRat::zero),
    ];
    orient2d_rat(&p0, &p1, &p2)
}

/// Adaptive exact 2D orientation sign:
/// `+1` if `(pa, pb, pc)` is CCW, `-1` if CW, `0` if collinear.
pub fn orient2d_f64(pa: [f64; 2], pb: [f64; 2], pc: [f64; 2]) -> i8 {
    let det_left = (pa[0] - pc[0]) * (pb[1] - pc[1]);
    let det_right = (pa[1] - pc[1]) * (pb[0] - pc[0]);
    let det = det_left - det_right;

    let det_sum = if det_left > 0.0 {
        if det_right <= 0.0 {
            return 1;
        } else {
            det_left + det_right
        }
    } else if det_left < 0.0 {
        if det_right >= 0.0 {
            return -1;
        } else {
            -det_left - det_right
        }
    } else {
        return orient2d_exact_f64(pa, pb, pc);
    };

    let err_bound = CCW_ERR_BOUND_A * det_sum;
    if det.is_finite() && det_sum.is_finite() && (det > err_bound || -det > err_bound) {
        return if det > 0.0 { 1 } else { -1 };
    }

    // Try fast exact expansion for well-scaled finite inputs without overflow/underflow.
    let acx = two_sum(pa[0], -pc[0]);
    let acy = two_sum(pa[1], -pc[1]);
    let bcx = two_sum(pb[0], -pc[0]);
    let bcy = two_sum(pb[1], -pc[1]);
    let l1 = scale_expansion(&[acx.1, acx.0], bcy.0);
    let l2 = scale_expansion(&[acx.1, acx.0], bcy.1);
    let r1 = scale_expansion(&[acy.1, acy.0], -bcx.0);
    let r2 = scale_expansion(&[acy.1, acy.0], -bcx.1);
    let s1 = expansion_sum(&l1, &l2);
    let s2 = expansion_sum(&r1, &r2);
    let sum = expansion_sum(&s1, &s2);
    if sum.iter().all(|v| v.is_finite()) && sum.iter().all(|v| *v == 0.0 || v.abs() > 1e-290) {
        return expansion_sign(&sum);
    }
    orient2d_exact_f64(pa, pb, pc)
}

/// Adaptive exact 3D orientation sign of `pd` relative to plane `(pa, pb, pc)`.
///
/// Positive when `((pa - pd) x (pb - pd)) . (pc - pd) > 0`, which equals
/// `((pb - pa) x (pc - pa)) . (pa - pd) > 0`.
/// Equivalently: `orient3d(pa, pb, pc, pd) > 0` when `pd` lies BELOW the CCW triangle
/// `(pa, pb, pc)` (opposite side from normal `(pb - pa) x (pc - pa)`).
pub fn orient3d_f64(pa: [f64; 3], pb: [f64; 3], pc: [f64; 3], pd: [f64; 3]) -> i8 {
    let adx = pa[0] - pd[0];
    let bdx = pb[0] - pd[0];
    let cdx = pc[0] - pd[0];
    let ady = pa[1] - pd[1];
    let bdy = pb[1] - pd[1];
    let cdy = pc[1] - pd[1];
    let adz = pa[2] - pd[2];
    let bdz = pb[2] - pd[2];
    let cdz = pc[2] - pd[2];

    let bdxcdy = bdx * cdy;
    let cdxbdy = cdx * bdy;
    let cdxady = cdx * ady;
    let adxcdy = adx * cdy;
    let adxbdy = adx * bdy;
    let bdxady = bdx * ady;

    let det = adz * (bdxcdy - cdxbdy) + bdz * (cdxady - adxcdy) + cdz * (adxbdy - bdxady);
    let permanent = (bdxcdy.abs() + cdxbdy.abs()) * adz.abs()
        + (cdxady.abs() + adxcdy.abs()) * bdz.abs()
        + (adxbdy.abs() + bdxady.abs()) * cdz.abs();
    let err_bound = O3D_ERR_BOUND_A * permanent;
    if det.is_finite() && permanent.is_finite() && (det > err_bound || -det > err_bound) {
        return if det > 0.0 { 1 } else { -1 };
    }

    let r = |p: [f64; 3]| -> Rat3 {
        [
            BigRat::from_f64(p[0]).unwrap_or_else(BigRat::zero),
            BigRat::from_f64(p[1]).unwrap_or_else(BigRat::zero),
            BigRat::from_f64(p[2]).unwrap_or_else(BigRat::zero),
        ]
    };
    let a = r(pa);
    let b = r(pb);
    let c = r(pc);
    let d = r(pd);
    orient3d_rat(&a, &b, &c, &d)
}

// ============================================================================
// Arbitrary-precision unsigned integer (base 2^64, little-endian limbs)
// ============================================================================

/// Little-endian base-2^64 unsigned integer. Invariant: no trailing zero limbs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigUint {
    limbs: Vec<u64>,
}

impl BigUint {
    #[inline]
    pub fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    #[inline]
    pub fn one() -> Self {
        Self { limbs: vec![1] }
    }

    #[inline]
    pub fn from_u64(v: u64) -> Self {
        if v == 0 {
            Self::zero()
        } else {
            Self { limbs: vec![v] }
        }
    }

    #[inline]
    pub fn from_u128(v: u128) -> Self {
        if v == 0 {
            Self::zero()
        } else if v <= u64::MAX as u128 {
            Self {
                limbs: vec![v as u64],
            }
        } else {
            Self {
                limbs: vec![v as u64, (v >> 64) as u64],
            }
        }
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    #[inline]
    pub fn is_one(&self) -> bool {
        self.limbs.len() == 1 && self.limbs[0] == 1
    }

    #[inline]
    pub fn is_even(&self) -> bool {
        self.limbs.is_empty() || (self.limbs[0] & 1) == 0
    }

    #[inline]
    pub fn bit_len(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(&top) => (self.limbs.len() - 1) * 64 + (64 - top.leading_zeros() as usize),
        }
    }

    #[inline]
    pub fn trailing_zeros(&self) -> usize {
        let mut count = 0;
        for &limb in &self.limbs {
            if limb == 0 {
                count += 64;
            } else {
                return count + limb.trailing_zeros() as usize;
            }
        }
        count
    }

    #[inline]
    pub fn bit(&self, idx: usize) -> bool {
        let limb_idx = idx / 64;
        if limb_idx >= self.limbs.len() {
            return false;
        }
        ((self.limbs[limb_idx] >> (idx % 64)) & 1) != 0
    }

    fn normalize(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    pub fn add_ref(&self, rhs: &Self) -> Self {
        let n = self.limbs.len().max(rhs.limbs.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry = 0u128;
        for i in 0..n {
            let a = self.limbs.get(i).copied().unwrap_or(0) as u128;
            let b = rhs.limbs.get(i).copied().unwrap_or(0) as u128;
            let sum = a + b + carry;
            out.push(sum as u64);
            carry = sum >> 64;
        }
        if carry != 0 {
            out.push(carry as u64);
        }
        Self { limbs: out }
    }

    /// Computes `self - rhs`, assuming `self >= rhs`.
    pub fn sub_ref(&self, rhs: &Self) -> Self {
        debug_assert!(self >= rhs);
        let mut out = Vec::with_capacity(self.limbs.len());
        let mut borrow = 0i128;
        for i in 0..self.limbs.len() {
            let a = self.limbs[i] as i128;
            let b = rhs.limbs.get(i).copied().unwrap_or(0) as i128;
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i128 << 64;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(diff as u64);
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    pub fn mul_u64(&self, m: u64) -> Self {
        if m == 0 || self.is_zero() {
            return Self::zero();
        }
        if m == 1 {
            return self.clone();
        }
        let mut out = Vec::with_capacity(self.limbs.len() + 1);
        let mut carry = 0u128;
        let m128 = m as u128;
        for &a in &self.limbs {
            let prod = a as u128 * m128 + carry;
            out.push(prod as u64);
            carry = prod >> 64;
        }
        if carry != 0 {
            out.push(carry as u64);
        }
        Self { limbs: out }
    }

    pub fn mul_ref(&self, rhs: &Self) -> Self {
        if self.is_zero() || rhs.is_zero() {
            return Self::zero();
        }
        if self.is_one() {
            return rhs.clone();
        }
        if rhs.is_one() {
            return self.clone();
        }
        let mut out = vec![0u64; self.limbs.len() + rhs.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            if a == 0 {
                continue;
            }
            let a128 = a as u128;
            let mut carry = 0u128;
            for (j, &b) in rhs.limbs.iter().enumerate() {
                let idx = i + j;
                let prod = a128 * (b as u128) + (out[idx] as u128) + carry;
                out[idx] = prod as u64;
                carry = prod >> 64;
            }
            let mut idx = i + rhs.limbs.len();
            while carry != 0 {
                let sum = out[idx] as u128 + carry;
                out[idx] = sum as u64;
                carry = sum >> 64;
                idx += 1;
            }
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    pub fn shl(&self, shift: usize) -> Self {
        if self.is_zero() || shift == 0 {
            return self.clone();
        }
        let word_shift = shift / 64;
        let bit_shift = shift % 64;
        let mut out = vec![0u64; word_shift + self.limbs.len() + 1];
        if bit_shift == 0 {
            out[word_shift..word_shift + self.limbs.len()].copy_from_slice(&self.limbs);
        } else {
            let mut carry = 0u64;
            for (i, &limb) in self.limbs.iter().enumerate() {
                out[word_shift + i] = (limb << bit_shift) | carry;
                carry = limb >> (64 - bit_shift);
            }
            out[word_shift + self.limbs.len()] = carry;
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    pub fn shr(&self, shift: usize) -> Self {
        let word_shift = shift / 64;
        let bit_shift = shift % 64;
        if word_shift >= self.limbs.len() {
            return Self::zero();
        }
        let new_len = self.limbs.len() - word_shift;
        let mut out = vec![0u64; new_len];
        if bit_shift == 0 {
            out.copy_from_slice(&self.limbs[word_shift..]);
        } else {
            for (i, slot) in out.iter_mut().enumerate() {
                let lo = self.limbs[word_shift + i] >> bit_shift;
                let hi =
                    self.limbs.get(word_shift + i + 1).copied().unwrap_or(0) << (64 - bit_shift);
                *slot = lo | hi;
            }
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    /// Exact division and remainder: `self = q * rhs + r`, `0 <= r < rhs`.
    /// Panics if `rhs == 0`.
    pub fn div_rem(&self, rhs: &Self) -> (Self, Self) {
        assert!(!rhs.is_zero(), "division by zero");
        match self.cmp(rhs) {
            Ordering::Less => return (Self::zero(), self.clone()),
            Ordering::Equal => return (Self::one(), Self::zero()),
            Ordering::Greater => {}
        }
        if rhs.is_one() {
            return (self.clone(), Self::zero());
        }
        if rhs.limbs.len() == 1 {
            let d = rhs.limbs[0] as u128;
            let mut q = vec![0u64; self.limbs.len()];
            let mut rem = 0u128;
            for i in (0..self.limbs.len()).rev() {
                let cur = (rem << 64) | (self.limbs[i] as u128);
                q[i] = (cur / d) as u64;
                rem = cur % d;
            }
            let mut q_res = Self { limbs: q };
            q_res.normalize();
            return (q_res, Self::from_u64(rem as u64));
        }

        // Fast binary shift-subtract division.
        let mut r = self.clone();
        let d_bits = rhs.bit_len();
        let mut q = Self::zero();
        while r >= *rhs {
            let r_bits = r.bit_len();
            let mut shift = r_bits - d_bits;
            let mut shifted = rhs.shl(shift);
            if shifted > r {
                shift -= 1;
                shifted = rhs.shl(shift);
            }
            r = r.sub_ref(&shifted);
            let word = shift / 64;
            let bit = shift % 64;
            if q.limbs.len() <= word {
                q.limbs.resize(word + 1, 0);
            }
            q.limbs[word] |= 1u64 << bit;
        }
        q.normalize();
        (q, r)
    }

    pub fn div_exact(&self, rhs: &Self) -> Self {
        let (q, r) = self.div_rem(rhs);
        debug_assert!(r.is_zero(), "expected exact division");
        q
    }

    /// Stein's binary GCD (no division required).
    pub fn gcd(mut a: Self, mut b: Self) -> Self {
        if a.is_zero() {
            return b;
        }
        if b.is_zero() {
            return a;
        }
        if a.is_one() || b.is_one() {
            return Self::one();
        }
        let tz_a = a.trailing_zeros();
        let tz_b = b.trailing_zeros();
        let common_tz = tz_a.min(tz_b);
        a = a.shr(tz_a);
        b = b.shr(tz_b);
        loop {
            match a.cmp(&b) {
                Ordering::Equal => return a.shl(common_tz),
                Ordering::Greater => {
                    a = a.sub_ref(&b);
                    let tz = a.trailing_zeros();
                    a = a.shr(tz);
                }
                Ordering::Less => {
                    b = b.sub_ref(&a);
                    let tz = b.trailing_zeros();
                    b = b.shr(tz);
                }
            }
        }
    }

    pub fn lcm(a: &Self, b: &Self) -> Self {
        if a.is_zero() || b.is_zero() {
            return Self::zero();
        }
        let g = Self::gcd(a.clone(), b.clone());
        a.div_exact(&g).mul_ref(b)
    }
}

impl Ord for BigUint {
    fn cmp(&self, other: &Self) -> Ordering {
        self.limbs.len().cmp(&other.limbs.len()).then_with(|| {
            for (a, b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
                match a.cmp(b) {
                    Ordering::Equal => continue,
                    non_eq => return non_eq,
                }
            }
            Ordering::Equal
        })
    }
}

impl PartialOrd for BigUint {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ============================================================================
// Arbitrary-precision signed integer
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigInt {
    neg: bool,
    mag: BigUint,
}

impl BigInt {
    #[inline]
    pub fn zero() -> Self {
        Self {
            neg: false,
            mag: BigUint::zero(),
        }
    }

    #[inline]
    pub fn one() -> Self {
        Self {
            neg: false,
            mag: BigUint::one(),
        }
    }

    #[inline]
    pub fn from_i64(v: i64) -> Self {
        Self {
            neg: v < 0,
            mag: BigUint::from_u64(v.unsigned_abs()),
        }
    }

    #[inline]
    pub fn from_parts(neg: bool, mag: BigUint) -> Self {
        if mag.is_zero() {
            Self::zero()
        } else {
            Self { neg, mag }
        }
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.mag.is_zero()
    }

    #[inline]
    pub fn is_neg(&self) -> bool {
        self.neg
    }

    #[inline]
    pub fn sign(&self) -> i8 {
        if self.mag.is_zero() {
            0
        } else if self.neg {
            -1
        } else {
            1
        }
    }

    #[inline]
    pub fn mag(&self) -> &BigUint {
        &self.mag
    }

    pub fn add_ref(&self, rhs: &Self) -> Self {
        if self.neg == rhs.neg {
            Self::from_parts(self.neg, self.mag.add_ref(&rhs.mag))
        } else {
            match self.mag.cmp(&rhs.mag) {
                Ordering::Equal => Self::zero(),
                Ordering::Greater => Self::from_parts(self.neg, self.mag.sub_ref(&rhs.mag)),
                Ordering::Less => Self::from_parts(rhs.neg, rhs.mag.sub_ref(&self.mag)),
            }
        }
    }

    pub fn sub_ref(&self, rhs: &Self) -> Self {
        if self.neg != rhs.neg {
            Self::from_parts(self.neg, self.mag.add_ref(&rhs.mag))
        } else {
            match self.mag.cmp(&rhs.mag) {
                Ordering::Equal => Self::zero(),
                Ordering::Greater => Self::from_parts(self.neg, self.mag.sub_ref(&rhs.mag)),
                Ordering::Less => Self::from_parts(!rhs.neg, rhs.mag.sub_ref(&self.mag)),
            }
        }
    }

    pub fn mul_ref(&self, rhs: &Self) -> Self {
        if self.is_zero() || rhs.is_zero() {
            return Self::zero();
        }
        Self::from_parts(self.neg ^ rhs.neg, self.mag.mul_ref(&rhs.mag))
    }

    pub fn neg_ref(&self) -> Self {
        if self.is_zero() {
            Self::zero()
        } else {
            Self {
                neg: !self.neg,
                mag: self.mag.clone(),
            }
        }
    }

    pub fn div_exact_uint(&self, d: &BigUint) -> Self {
        Self::from_parts(self.neg, self.mag.div_exact(d))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.neg, other.neg) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.mag.cmp(&other.mag),
            (true, true) => other.mag.cmp(&self.mag),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ============================================================================
// Normalized arbitrary-precision rational number
// ============================================================================

/// Normalized rational `num / den` with `den > 0`, `gcd(|num|, den) = 1`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigRat {
    pub num: BigInt,
    pub den: BigUint,
}

impl BigRat {
    #[inline]
    pub fn zero() -> Self {
        Self {
            num: BigInt::zero(),
            den: BigUint::one(),
        }
    }

    #[inline]
    pub fn one() -> Self {
        Self {
            num: BigInt::one(),
            den: BigUint::one(),
        }
    }

    #[inline]
    pub fn from_i64(v: i64) -> Self {
        Self {
            num: BigInt::from_i64(v),
            den: BigUint::one(),
        }
    }

    pub fn from_parts(num: BigInt, den: BigUint) -> Self {
        assert!(!den.is_zero(), "BigRat denominator must be nonzero");
        if num.is_zero() {
            return Self::zero();
        }
        if den.is_one() {
            return Self { num, den };
        }
        let g = BigUint::gcd(num.mag.clone(), den.clone());
        if g.is_one() {
            Self { num, den }
        } else {
            Self {
                num: num.div_exact_uint(&g),
                den: den.div_exact(&g),
            }
        }
    }

    /// Exact conversion from finite IEEE-754 `f64` to normalized `BigRat`.
    pub fn from_f64(x: f64) -> Option<Self> {
        if !x.is_finite() {
            return None;
        }
        let bits = x.to_bits();
        let neg = (bits >> 63) != 0;
        let exp_bits = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & ((1u64 << 52) - 1);
        if exp_bits == 0 && frac == 0 {
            return Some(Self::zero());
        }
        let (mut mant, mut exp) = if exp_bits == 0 {
            (frac, -1074i32)
        } else {
            ((1u64 << 52) | frac, exp_bits - 1023 - 52)
        };
        let tz = mant.trailing_zeros() as i32;
        mant >>= tz;
        exp += tz;
        let mag = BigUint::from_u64(mant);
        if exp >= 0 {
            Some(Self {
                num: BigInt::from_parts(neg, mag.shl(exp as usize)),
                den: BigUint::one(),
            })
        } else {
            Some(Self {
                num: BigInt::from_parts(neg, mag),
                den: BigUint::one().shl((-exp) as usize),
            })
        }
    }

    /// Correctly rounded (round-to-nearest-even) conversion back to IEEE-754 `f64`.
    pub fn to_f64(&self) -> f64 {
        if self.is_zero() {
            return 0.0;
        }
        let neg = self.num.neg;
        let n = &self.num.mag;
        let d = &self.den;
        if d.is_one() && n.limbs.len() == 1 {
            let v = n.limbs[0] as f64;
            return if neg { -v } else { v };
        }
        // Compute binary exponent e such that 2^e <= n/d < 2^(e+1).
        let nb = n.bit_len() as isize;
        let db = d.bit_len() as isize;
        let mut e = nb - db;
        let cmp_scaled = |exp: isize| -> Ordering {
            if exp >= 0 {
                n.cmp(&d.shl(exp as usize))
            } else {
                n.shl((-exp) as usize).cmp(d)
            }
        };
        if cmp_scaled(e) == Ordering::Less {
            e -= 1;
        } else if cmp_scaled(e + 1) != Ordering::Less {
            e += 1;
        }
        // Handle overflow to infinity.
        if e > 1023 {
            return if neg {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        // Handle subnormals (e < -1022).
        let (target_shift, is_subnormal) = if e < -1022 {
            // We want integer value rounded from (n/d) * 2^1074.
            (1074isize, true)
        } else {
            // We want 53-bit significand: integer rounded from (n/d) * 2^(52 - e).
            (52 - e, false)
        };
        let (num_s, den_s) = if target_shift >= 0 {
            (n.shl(target_shift as usize), d.clone())
        } else {
            (n.clone(), d.shl((-target_shift) as usize))
        };
        let (mut q, r) = num_s.div_rem(&den_s);
        // Round to nearest, ties to even: compare 2*r vs den_s.
        let twice_r = r.shl(1);
        match twice_r.cmp(&den_s) {
            Ordering::Greater => q = q.add_ref(&BigUint::one()),
            Ordering::Equal if !q.is_even() => q = q.add_ref(&BigUint::one()),
            _ => {}
        }
        let val = if is_subnormal {
            let bits = q.limbs.first().copied().unwrap_or(0);
            f64::from_bits(bits)
        } else {
            let mut q_u64 = q.limbs.first().copied().unwrap_or(0);
            let mut exp = e;
            if q_u64 == (1u64 << 53) {
                q_u64 >>= 1;
                exp += 1;
            }
            if exp > 1023 {
                f64::INFINITY
            } else {
                let exp_bits = ((exp + 1023) as u64) << 52;
                let frac_bits = q_u64 & ((1u64 << 52) - 1);
                f64::from_bits(exp_bits | frac_bits)
            }
        };
        if neg { -val } else { val }
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.num.is_zero()
    }

    #[inline]
    pub fn sign(&self) -> i8 {
        self.num.sign()
    }

    pub fn abs(&self) -> Self {
        Self {
            num: BigInt::from_parts(false, self.num.mag.clone()),
            den: self.den.clone(),
        }
    }

    pub fn neg_ref(&self) -> Self {
        Self {
            num: self.num.neg_ref(),
            den: self.den.clone(),
        }
    }

    pub fn add_ref(&self, rhs: &Self) -> Self {
        if self.is_zero() {
            return rhs.clone();
        }
        if rhs.is_zero() {
            return self.clone();
        }
        if self.den == rhs.den {
            return Self::from_parts(self.num.add_ref(&rhs.num), self.den.clone());
        }
        let num = self
            .num
            .mul_ref(&BigInt::from_parts(false, rhs.den.clone()))
            .add_ref(
                &rhs.num
                    .mul_ref(&BigInt::from_parts(false, self.den.clone())),
            );
        let den = self.den.mul_ref(&rhs.den);
        Self::from_parts(num, den)
    }

    pub fn sub_ref(&self, rhs: &Self) -> Self {
        if rhs.is_zero() {
            return self.clone();
        }
        if self.is_zero() {
            return rhs.neg_ref();
        }
        if self.den == rhs.den {
            return Self::from_parts(self.num.sub_ref(&rhs.num), self.den.clone());
        }
        let num = self
            .num
            .mul_ref(&BigInt::from_parts(false, rhs.den.clone()))
            .sub_ref(
                &rhs.num
                    .mul_ref(&BigInt::from_parts(false, self.den.clone())),
            );
        let den = self.den.mul_ref(&rhs.den);
        Self::from_parts(num, den)
    }

    pub fn mul_ref(&self, rhs: &Self) -> Self {
        if self.is_zero() || rhs.is_zero() {
            return Self::zero();
        }
        let num = self.num.mul_ref(&rhs.num);
        let den = self.den.mul_ref(&rhs.den);
        Self::from_parts(num, den)
    }

    pub fn div_ref(&self, rhs: &Self) -> Self {
        assert!(!rhs.is_zero(), "BigRat division by zero");
        if self.is_zero() {
            return Self::zero();
        }
        let neg = self.num.neg ^ rhs.num.neg;
        let num = BigInt::from_parts(neg, self.num.mag.mul_ref(&rhs.den));
        let den = self.den.mul_ref(&rhs.num.mag);
        Self::from_parts(num, den)
    }
}

impl Ord for BigRat {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.sign(), other.sign()) {
            (a, b) if a != b => a.cmp(&b),
            (0, 0) => Ordering::Equal,
            (s, _) => {
                // Fast bit-length bound avoids multiplication when magnitudes clearly differ.
                let lhs_est = self.num.mag.bit_len() as isize + other.den.bit_len() as isize;
                let rhs_est = other.num.mag.bit_len() as isize + self.den.bit_len() as isize;
                let mag_cmp = if lhs_est + 1 < rhs_est {
                    Ordering::Less
                } else if rhs_est + 1 < lhs_est {
                    Ordering::Greater
                } else {
                    self.num
                        .mag
                        .mul_ref(&other.den)
                        .cmp(&other.num.mag.mul_ref(&self.den))
                };
                if s > 0 { mag_cmp } else { mag_cmp.reverse() }
            }
        }
    }
}

impl PartialOrd for BigRat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Add for &BigRat {
    type Output = BigRat;
    fn add(self, rhs: Self) -> BigRat {
        self.add_ref(rhs)
    }
}

impl Sub for &BigRat {
    type Output = BigRat;
    fn sub(self, rhs: Self) -> BigRat {
        self.sub_ref(rhs)
    }
}

impl Mul for &BigRat {
    type Output = BigRat;
    fn mul(self, rhs: Self) -> BigRat {
        self.mul_ref(rhs)
    }
}

impl Div for &BigRat {
    type Output = BigRat;
    fn div(self, rhs: Self) -> BigRat {
        self.div_ref(rhs)
    }
}

impl Neg for &BigRat {
    type Output = BigRat;
    fn neg(self) -> BigRat {
        self.neg_ref()
    }
}

// ============================================================================
// Exact 2D / 3D geometry primitives
// ============================================================================

pub type Rat2 = [BigRat; 2];
pub type Rat3 = [BigRat; 3];

/// Canonical primitive integer plane equation `a*x + b*y + c*z + d = 0`.
/// Invariants: `gcd(|a|, |b|, |c|, |d|) = 1` and first nonzero entry of `(a, b, c)` is `> 0`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlaneKey(pub [BigInt; 4]);

impl PlaneKey {
    /// Evaluates the exact signed numerator `a*p.x + b*p.y + c*p.z + d` (sign matches side of plane).
    pub fn eval(&self, p: &Rat3) -> BigRat {
        let a = BigRat::from_parts(self.0[0].clone(), BigUint::one());
        let b = BigRat::from_parts(self.0[1].clone(), BigUint::one());
        let c = BigRat::from_parts(self.0[2].clone(), BigUint::one());
        let d = BigRat::from_parts(self.0[3].clone(), BigUint::one());
        a.mul_ref(&p[0])
            .add_ref(&b.mul_ref(&p[1]))
            .add_ref(&c.mul_ref(&p[2]))
            .add_ref(&d)
    }

    /// Projection axis (0 = X, 1 = Y, 2 = Z) maximizing `|normal[axis]|`, breaking ties X < Y < Z.
    pub fn projection_axis(&self) -> usize {
        let ax = &self.0[0].mag;
        let ay = &self.0[1].mag;
        let az = &self.0[2].mag;
        if ax >= ay && ax >= az {
            0
        } else if ay >= az {
            1
        } else {
            2
        }
    }

    /// Exact sign of the normal's component along `axis` (`-1`, `0`, or `+1`).
    pub fn normal_sign(&self, axis: usize) -> i8 {
        self.0[axis].sign()
    }
}

/// Projects a 3D exact point onto 2D keeping positive orientation when looking down `+normal`.
#[inline]
pub fn project_3d(p: &Rat3, axis: usize, flip_2d: bool) -> Rat2 {
    let (u, v) = match axis {
        0 => (p[1].clone(), p[2].clone()), // drop X: (Y, Z)
        1 => (p[2].clone(), p[0].clone()), // drop Y: (Z, X)
        _ => (p[0].clone(), p[1].clone()), // drop Z: (X, Y)
    };
    if flip_2d { [v, u] } else { [u, v] }
}

/// Exact `sub(a, b) = a - b` in 3D.
pub fn sub3(a: &Rat3, b: &Rat3) -> Rat3 {
    [
        a[0].sub_ref(&b[0]),
        a[1].sub_ref(&b[1]),
        a[2].sub_ref(&b[2]),
    ]
}

/// Exact `cross(a, b)` in 3D.
pub fn cross3(a: &Rat3, b: &Rat3) -> Rat3 {
    [
        a[1].mul_ref(&b[2]).sub_ref(&a[2].mul_ref(&b[1])),
        a[2].mul_ref(&b[0]).sub_ref(&a[0].mul_ref(&b[2])),
        a[0].mul_ref(&b[1]).sub_ref(&a[1].mul_ref(&b[0])),
    ]
}

/// Exact `dot(a, b)` in 3D.
pub fn dot3(a: &Rat3, b: &Rat3) -> BigRat {
    a[0].mul_ref(&b[0])
        .add_ref(&a[1].mul_ref(&b[1]))
        .add_ref(&a[2].mul_ref(&b[2]))
}

/// Computes the canonical plane key for triangle `(p0, p1, p2)` and whether its normal was negated.
/// Returns `None` for collinear/zero-area triangles.
pub fn canonical_plane(p0: &Rat3, p1: &Rat3, p2: &Rat3) -> Option<(PlaneKey, bool)> {
    let e1 = sub3(p1, p0);
    let e2 = sub3(p2, p0);
    let n = cross3(&e1, &e2);
    if n[0].is_zero() && n[1].is_zero() && n[2].is_zero() {
        return None;
    }
    let d = dot3(&n, p0).neg_ref();
    let coeffs = [&n[0], &n[1], &n[2], &d];
    let mut common_den = BigUint::one();
    for c in coeffs {
        common_den = BigUint::lcm(&common_den, &c.den);
    }
    let mut ints = [
        BigInt::zero(),
        BigInt::zero(),
        BigInt::zero(),
        BigInt::zero(),
    ];
    for (i, c) in coeffs.iter().enumerate() {
        let scale = common_den.div_exact(&c.den);
        ints[i] = c.num.mul_ref(&BigInt::from_parts(false, scale));
    }
    let mut g = BigUint::zero();
    for v in &ints {
        g = BigUint::gcd(g, v.mag.clone());
    }
    if !g.is_zero() && !g.is_one() {
        for v in &mut ints {
            *v = v.div_exact_uint(&g);
        }
    }
    let first_sign = if !ints[0].is_zero() {
        ints[0].sign()
    } else if !ints[1].is_zero() {
        ints[1].sign()
    } else {
        ints[2].sign()
    };
    let flipped = first_sign < 0;
    if flipped {
        for v in &mut ints {
            *v = v.neg_ref();
        }
    }
    Some((PlaneKey(ints), flipped))
}

/// Exact 3D orientation sign of `d` relative to triangle `(a, b, c)`:
/// `sign(((a - d) x (b - d)) . (c - d))`.
pub fn orient3d_rat(a: &Rat3, b: &Rat3, c: &Rat3, d: &Rat3) -> i8 {
    let ad = sub3(a, d);
    let bd = sub3(b, d);
    let cd = sub3(c, d);
    dot3(&cross3(&ad, &bd), &cd).sign()
}

/// Exact 2D cross product `(b - a) x (c - a)`.
pub fn orient2d_value(a: &Rat2, b: &Rat2, c: &Rat2) -> BigRat {
    let abx = b[0].sub_ref(&a[0]);
    let aby = b[1].sub_ref(&a[1]);
    let acx = c[0].sub_ref(&a[0]);
    let acy = c[1].sub_ref(&a[1]);
    abx.mul_ref(&acy).sub_ref(&aby.mul_ref(&acx))
}

/// Exact 2D orientation sign: `+1` CCW, `-1` CW, `0` collinear.
pub fn orient2d_rat(a: &Rat2, b: &Rat2, c: &Rat2) -> i8 {
    orient2d_value(a, b, c).sign()
}

/// True when `p` lies strictly on segment `(a, b)` or at either endpoint.
pub fn point_on_segment_rat(p: &Rat2, a: &Rat2, b: &Rat2) -> bool {
    if orient2d_rat(a, b, p) != 0 {
        return false;
    }
    let min_x = (&a[0]).min(&b[0]);
    let max_x = (&a[0]).max(&b[0]);
    let min_y = (&a[1]).min(&b[1]);
    let max_y = (&a[1]).max(&b[1]);
    &p[0] >= min_x && &p[0] <= max_x && &p[1] >= min_y && &p[1] <= max_y
}

/// Exact intersection of two 2D closed segments `(a, b)` and `(c, d)`.
/// Returns the unique crossing point if they intersect properly or at a point,
/// or `None` if disjoint (collinear overlapping endpoints are handled separately by endpoint checks).
pub fn segment_proper_or_touch_intersect(a: &Rat2, b: &Rat2, c: &Rat2, d: &Rat2) -> Option<Rat2> {
    let dx1 = b[0].sub_ref(&a[0]);
    let dy1 = b[1].sub_ref(&a[1]);
    let dx2 = d[0].sub_ref(&c[0]);
    let dy2 = d[1].sub_ref(&c[1]);
    let denom = dx1.mul_ref(&dy2).sub_ref(&dy1.mul_ref(&dx2));
    if denom.is_zero() {
        return None;
    }
    let cx_ax = c[0].sub_ref(&a[0]);
    let cy_ay = c[1].sub_ref(&a[1]);
    let t_num = cx_ax.mul_ref(&dy2).sub_ref(&cy_ay.mul_ref(&dx2));
    let u_num = cx_ax.mul_ref(&dy1).sub_ref(&cy_ay.mul_ref(&dx1));
    let one = BigRat::one();
    let zero = BigRat::zero();
    let t = t_num.div_ref(&denom);
    let u = u_num.div_ref(&denom);
    if t >= zero && t <= one && u >= zero && u <= one {
        Some([
            a[0].add_ref(&dx1.mul_ref(&t)),
            a[1].add_ref(&dy1.mul_ref(&t)),
        ])
    } else {
        None
    }
}

/// Exact parameter `t` in `[0, 1]` of collinear point `p` along non-degenerate segment `(a, b)`.
pub fn segment_param(a: &Rat2, b: &Rat2, p: &Rat2) -> BigRat {
    let dx = b[0].sub_ref(&a[0]);
    if !dx.is_zero() {
        p[0].sub_ref(&a[0]).div_ref(&dx)
    } else {
        let dy = b[1].sub_ref(&a[1]);
        p[1].sub_ref(&a[1]).div_ref(&dy)
    }
}

/// Returns `true` if `p` lies strictly inside CCW triangle `(a, b, c)`.
pub fn point_strictly_in_triangle_rat(p: &Rat2, a: &Rat2, b: &Rat2, c: &Rat2) -> bool {
    orient2d_rat(a, b, p) > 0 && orient2d_rat(b, c, p) > 0 && orient2d_rat(c, a, p) > 0
}

/// Returns `true` if `p` lies inside or on the boundary of CCW triangle `(a, b, c)`.
pub fn point_in_or_on_triangle_rat(p: &Rat2, a: &Rat2, b: &Rat2, c: &Rat2) -> bool {
    orient2d_rat(a, b, p) >= 0 && orient2d_rat(b, c, p) >= 0 && orient2d_rat(c, a, p) >= 0
}

/// Exact twice signed area of a 2D polygon cycle.
pub fn polygon_area2_rat(pts: &[Rat2]) -> BigRat {
    let n = pts.len();
    if n < 3 {
        return BigRat::zero();
    }
    let mut sum = BigRat::zero();
    for i in 0..n {
        let a = &pts[i];
        let b = &pts[(i + 1) % n];
        let term = a[0].mul_ref(&b[1]).sub_ref(&b[0].mul_ref(&a[1]));
        sum = sum.add_ref(&term);
    }
    sum
}

/// Exact point-in-simple-polygon test (ray cast along `+X`, returns true if strictly inside).
/// Caller handles boundary points separately if needed.
pub fn point_strictly_in_polygon_rat(p: &Rat2, poly: &[Rat2]) -> bool {
    let n = poly.len();
    let mut inside = false;
    for i in 0..n {
        let a = &poly[i];
        let b = &poly[(i + 1) % n];
        if point_on_segment_rat(p, a, b) {
            return false;
        }
        let cond_a = a[1] > p[1];
        let cond_b = b[1] > p[1];
        if cond_a != cond_b {
            // Crossing x = a.x + (b.x - a.x) * (p.y - a.y) / (b.y - a.y)
            let dy = b[1].sub_ref(&a[1]);
            let lhs = p[0].sub_ref(&a[0]).mul_ref(&dy);
            let rhs = b[0].sub_ref(&a[0]).mul_ref(&p[1].sub_ref(&a[1]));
            let strictly_right = if dy.sign() > 0 { lhs < rhs } else { lhs > rhs };
            if strictly_right {
                inside = !inside;
            }
        }
    }
    inside
}

/// Exact intersection of a 3D triangle `(v0, v1, v2)` with a plane `P`.
/// Returns:
/// - `TriPlaneHit::None` if disjoint
/// - `TriPlaneHit::Coplanar` if all three vertices lie on `P`
/// - `TriPlaneHit::Point(p)` if it touches at a single vertex
/// - `TriPlaneHit::Segment(p, q)` if it crosses or touches along an edge (with `p != q`).
pub enum TriPlaneHit {
    None,
    Coplanar,
    Point(Rat3),
    Segment(Rat3, Rat3),
}

pub fn intersect_tri_plane(v: [&Rat3; 3], plane: &PlaneKey) -> TriPlaneHit {
    let d = [plane.eval(v[0]), plane.eval(v[1]), plane.eval(v[2])];
    let s = [d[0].sign(), d[1].sign(), d[2].sign()];
    if s[0] == 0 && s[1] == 0 && s[2] == 0 {
        return TriPlaneHit::Coplanar;
    }
    if (s[0] > 0 && s[1] > 0 && s[2] > 0) || (s[0] < 0 && s[1] < 0 && s[2] < 0) {
        return TriPlaneHit::None;
    }
    let mut hits: Vec<Rat3> = Vec::with_capacity(3);
    for i in 0..3 {
        if s[i] == 0 && !hits.contains(v[i]) {
            hits.push(v[i].clone());
        }
    }
    for (i, j) in [(0, 1), (1, 2), (2, 0)] {
        if (s[i] > 0 && s[j] < 0) || (s[i] < 0 && s[j] > 0) {
            let denom = d[j].sub_ref(&d[i]);
            let t = d[i].neg_ref().div_ref(&denom);
            let p = [
                v[i][0].add_ref(&v[j][0].sub_ref(&v[i][0]).mul_ref(&t)),
                v[i][1].add_ref(&v[j][1].sub_ref(&v[i][1]).mul_ref(&t)),
                v[i][2].add_ref(&v[j][2].sub_ref(&v[i][2]).mul_ref(&t)),
            ];
            if !hits.contains(&p) {
                hits.push(p);
            }
        }
    }
    match hits.len() {
        0 => TriPlaneHit::None,
        1 => TriPlaneHit::Point(hits.pop().expect("len 1")),
        _ => TriPlaneHit::Segment(hits[0].clone(), hits[1].clone()),
    }
}

/// Clips a 2D segment `(p0, p1)` against a CCW triangle `(a, b, c)` using exact Cyrus-Beck clipping.
/// Returns `Some((q0, q1))` (possibly `q0 == q1` for a single touching point) or `None` if disjoint.
pub fn clip_segment_to_triangle_2d(
    p0: &Rat2,
    p1: &Rat2,
    a: &Rat2,
    b: &Rat2,
    c: &Rat2,
) -> Option<(Rat2, Rat2)> {
    let dir = [p1[0].sub_ref(&p0[0]), p1[1].sub_ref(&p0[1])];
    let mut t_min = BigRat::zero();
    let mut t_max = BigRat::one();
    let edges = [(a, b), (b, c), (c, a)];
    for (e0, e1) in edges {
        // Inside half-plane: (e1 - e0) x (p - e0) >= 0.
        let ex = e1[0].sub_ref(&e0[0]);
        let ey = e1[1].sub_ref(&e0[1]);
        let num = ex
            .mul_ref(&p0[1].sub_ref(&e0[1]))
            .sub_ref(&ey.mul_ref(&p0[0].sub_ref(&e0[0])));
        let den = ex.mul_ref(&dir[1]).sub_ref(&ey.mul_ref(&dir[0]));
        let ds = den.sign();
        if ds == 0 {
            if num.sign() < 0 {
                return None;
            }
        } else {
            let t = num.neg_ref().div_ref(&den);
            if ds > 0 {
                // Entering half-plane: t >= t_hit
                if t > t_min {
                    t_min = t;
                }
            } else {
                // Leaving half-plane: t <= t_hit
                if t < t_max {
                    t_max = t;
                }
            }
            if t_min > t_max {
                return None;
            }
        }
    }
    let lerp = |t: &BigRat| -> Rat2 {
        [
            p0[0].add_ref(&dir[0].mul_ref(t)),
            p0[1].add_ref(&dir[1].mul_ref(t)),
        ]
    };
    Some((lerp(&t_min), lerp(&t_max)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f64_bigrat_roundtrip() {
        let vals = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.5,
            -0.125,
            0.1,
            std::f64::consts::PI,
            1e-100,
            1e100,
            f64::MIN_POSITIVE,
            f64::from_bits(1), // smallest subnormal
        ];
        for v in vals {
            let r = BigRat::from_f64(v).unwrap();
            let back = r.to_f64();
            assert_eq!(back, v, "roundtrip failed for {v:e}");
        }
    }

    #[test]
    fn orient2d_and_orient3d_adaptive_match_exact() {
        let a = [0.0, 0.0];
        let b = [1.0, 1.0];
        let c = [2.0, 2.0];
        assert_eq!(orient2d_f64(a, b, c), 0);
        assert_eq!(orient2d_f64(a, b, [2.0, 2.0 + 1e-15]), 1);
        assert_eq!(orient2d_f64(a, b, [2.0, 2.0 - 1e-15]), -1);

        let p0 = [0.0, 0.0, 0.0];
        let p1 = [1.0, 0.0, 0.0];
        let p2 = [0.0, 1.0, 0.0];
        assert_eq!(orient3d_f64(p0, p1, p2, [0.0, 0.0, 0.0]), 0);
        assert_eq!(orient3d_f64(p0, p1, p2, [0.25, 0.25, 1e-15]), -1);
        assert_eq!(orient3d_f64(p0, p1, p2, [0.25, 0.25, -1e-15]), 1);
    }

    #[test]
    fn canonical_plane_matches_opposite_winding() {
        let r = |p: [f64; 3]| p.map(|v| BigRat::from_f64(v).unwrap());
        let p0 = r([0.0, 0.0, 1.0]);
        let p1 = r([1.0, 0.0, 1.0]);
        let p2 = r([0.0, 1.0, 1.0]);
        let (k1, f1) = canonical_plane(&p0, &p1, &p2).unwrap();
        let (k2, f2) = canonical_plane(&p0, &p2, &p1).unwrap();
        assert_eq!(k1, k2);
        assert_ne!(f1, f2);
    }
}
