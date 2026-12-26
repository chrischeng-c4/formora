//! Deterministic curve evaluation (constant, linear, 2D cubic Bezier, extrapolation)
//! and shortest-arc normalized quaternion sampling.
use formora_core::anim::{Channel, Extrapolation, Interpolation, Keyframe};
use formora_core::error::{Code, Error};

/// Evaluates a scalar animation channel at `time` (seconds).
/// Returns `Ok(None)` when the channel has no keyframes.
pub fn sample_channel(channel: &Channel, time: f64) -> Result<Option<f64>, Error> {
    if !time.is_finite() {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            "/time",
            "sample time must be finite",
        ));
    }
    let keys = &channel.keys;
    if keys.is_empty() {
        return Ok(None);
    }
    if keys.len() == 1 {
        return ensure_finite(keys[0].value, "/time").map(Some);
    }
    let first = &keys[0];
    let last = &keys[keys.len() - 1];
    let (sample_time, offset) = wrap_time(
        time,
        first.time,
        last.time,
        first.value,
        last.value,
        channel.extrapolation,
    )?;
    if sample_time <= first.time {
        return ensure_finite(first.value + offset, "/time").map(Some);
    }
    if sample_time >= last.time {
        return ensure_finite(last.value + offset, "/time").map(Some);
    }
    let right_idx = keys.partition_point(|k| k.time <= sample_time);
    if right_idx == 0 {
        return ensure_finite(first.value + offset, "/time").map(Some);
    }
    let left_idx = right_idx - 1;
    let value = eval_segment(keys, left_idx, right_idx, sample_time)?;
    ensure_finite(value + offset, "/time").map(Some)
}

/// Evaluates up to 4 quaternion channels (`x, y, z, w`) on the same entity with
/// shortest-arc hemisphere alignment between consecutive keyframes and normalizes the result.
pub fn sample_quaternion(
    channels: [Option<&Channel>; 4],
    resting: [f64; 4],
    time: f64,
) -> Result<[f64; 4], Error> {
    let mut raw = resting;
    // Collect unified key timestamps across all present channels so hemisphere flips
    // are aligned consistently per keyframe pair.
    let mut times = Vec::new();
    for ch in channels.into_iter().flatten() {
        for k in &ch.keys {
            times.push(k.time);
        }
    }
    times.sort_by(f64::total_cmp);
    times.dedup();
    if times.len() >= 2 {
        // Build aligned per-component clones when any consecutive key pair has negative dot product.
        let mut aligned: [Option<Channel>; 4] = [None, None, None, None];
        let mut prev_q = [0.0_f64; 4];
        let mut need_align = false;
        let mut samples = Vec::with_capacity(times.len());
        let mut flipped = Vec::with_capacity(times.len());
        for (i, &t) in times.iter().enumerate() {
            let mut q = resting;
            for c in 0..4 {
                if let Some(ch) = channels[c] {
                    if let Some(v) = sample_channel(ch, t)? {
                        q[c] = v;
                    }
                }
            }
            let mut is_flipped = false;
            if i > 0 {
                let dot: f64 = (0..4).map(|c| prev_q[c] * q[c]).sum();
                if dot < 0.0 {
                    for comp in &mut q {
                        *comp = -*comp;
                    }
                    is_flipped = true;
                    need_align = true;
                }
            }
            prev_q = q;
            samples.push((t, q));
            flipped.push(is_flipped);
        }
        if need_align {
            let fallback_extrap = channels
                .into_iter()
                .flatten()
                .next()
                .map_or(Extrapolation::Hold, |ch| ch.extrapolation);
            let flip_tan = |tan: Option<[f64; 2]>, is_flipped: bool| {
                tan.map(|[dt, dv]| if is_flipped { [dt, -dv] } else { [dt, dv] })
            };
            for c in 0..4 {
                let ch_opt = channels[c];
                let keys = samples
                    .iter()
                    .zip(&flipped)
                    .map(|((t, q), &is_flipped)| {
                        let orig = ch_opt.and_then(|ch| ch.keys.iter().find(|k| k.time == *t));
                        Keyframe {
                            time: *t,
                            value: q[c],
                            interpolation: orig.map_or(Interpolation::Linear, |k| k.interpolation),
                            in_tangent: flip_tan(orig.and_then(|k| k.in_tangent), is_flipped),
                            out_tangent: flip_tan(orig.and_then(|k| k.out_tangent), is_flipped),
                        }
                    })
                    .collect();
                aligned[c] = Some(Channel {
                    extrapolation: ch_opt.map_or(fallback_extrap, |ch| ch.extrapolation),
                    keys,
                });
            }
            for c in 0..4 {
                if let Some(ch) = &aligned[c] {
                    if let Some(v) = sample_channel(ch, time)? {
                        raw[c] = v;
                    }
                }
            }
        } else {
            for c in 0..4 {
                if let Some(ch) = channels[c] {
                    if let Some(v) = sample_channel(ch, time)? {
                        raw[c] = v;
                    }
                }
            }
        }
    } else {
        for c in 0..4 {
            if let Some(ch) = channels[c] {
                if let Some(v) = sample_channel(ch, time)? {
                    raw[c] = v;
                }
            }
        }
    }
    let len_sq: f64 = raw.iter().map(|v| v * v).sum();
    let len = libm::sqrt(len_sq);
    if !len.is_finite() || len == 0.0 {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            "/time",
            "sampled quaternion has zero or non-finite length",
        ));
    }
    Ok(raw.map(|v| v / len))
}

fn ensure_finite(value: f64, path: &str) -> Result<f64, Error> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(Error::new(
            Code::AnimValueNotFinite,
            path,
            "curve evaluation produced a non-finite value",
        ))
    }
}

fn wrap_time(
    time: f64,
    t_first: f64,
    t_last: f64,
    v_first: f64,
    v_last: f64,
    mode: Extrapolation,
) -> Result<(f64, f64), Error> {
    if time >= t_first && time <= t_last {
        return Ok((time, 0.0));
    }
    match mode {
        Extrapolation::Hold => Ok((time.clamp(t_first, t_last), 0.0)),
        Extrapolation::Cycle | Extrapolation::CycleOffset => {
            let period = t_last - t_first;
            if !period.is_finite() {
                return Err(Error::new(
                    Code::AnimValueNotFinite,
                    "/time",
                    "channel period overflows finite f64 range",
                ));
            }
            if period <= 0.0 {
                return Ok((t_first, 0.0));
            }
            let delta = time - t_first;
            let cycles = libm::floor(delta / period);
            let wrapped = (time - cycles * period).clamp(t_first, t_last);
            let offset = if mode == Extrapolation::CycleOffset {
                cycles * (v_last - v_first)
            } else {
                0.0
            };
            if !delta.is_finite()
                || !cycles.is_finite()
                || !wrapped.is_finite()
                || !offset.is_finite()
            {
                return Err(Error::new(
                    Code::AnimValueNotFinite,
                    "/time",
                    "cyclic extrapolation produced a non-finite value",
                ));
            }
            Ok((wrapped, offset))
        }
    }
}

fn eval_segment(
    keys: &[Keyframe],
    left_idx: usize,
    right_idx: usize,
    t: f64,
) -> Result<f64, Error> {
    let k0 = &keys[left_idx];
    let k1 = &keys[right_idx];
    let seg_dt = k1.time - k0.time;
    if !seg_dt.is_finite() {
        return Err(Error::new(
            Code::AnimValueNotFinite,
            "/time",
            "segment duration overflows finite f64 range",
        ));
    }
    if seg_dt <= 0.0 {
        return Ok(k0.value);
    }
    match k0.interpolation {
        Interpolation::Constant => Ok(k0.value),
        Interpolation::Linear => {
            let u = (t - k0.time) / seg_dt;
            Ok(k0.value + (k1.value - k0.value) * u)
        }
        Interpolation::Bezier => {
            let (dt_out, dv_out) = resolve_out_tangent(keys, left_idx, right_idx, seg_dt);
            let (dt_in, dv_in) = resolve_in_tangent(keys, left_idx, right_idx, seg_dt);
            let p0t = k0.time;
            let p1t = k0.time + dt_out;
            let p2t = k1.time - dt_in;
            let p3t = k1.time;
            let u = solve_bezier_u(p0t, p1t, p2t, p3t, t);
            let p0v = k0.value;
            let p1v = k0.value + dv_out;
            let p2v = k1.value - dv_in;
            let p3v = k1.value;
            ensure_finite(eval_cubic(p0v, p1v, p2v, p3v, u), "/time")
        }
    }
}

fn resolve_out_tangent(
    keys: &[Keyframe],
    left_idx: usize,
    right_idx: usize,
    seg_dt: f64,
) -> (f64, f64) {
    let k0 = &keys[left_idx];
    if let Some([dt, dv]) = k0.out_tangent {
        return (dt.clamp(0.0, seg_dt), dv);
    }
    let dt = seg_dt / 3.0;
    let dv = if left_idx > 0 {
        let prev = &keys[left_idx - 1];
        let next = &keys[right_idx];
        let span = next.time - prev.time;
        if span > 0.0 {
            ((next.value - prev.value) / span) * dt
        } else {
            0.0
        }
    } else {
        0.0
    };
    (dt, dv)
}

fn resolve_in_tangent(
    keys: &[Keyframe],
    left_idx: usize,
    right_idx: usize,
    seg_dt: f64,
) -> (f64, f64) {
    let k1 = &keys[right_idx];
    if let Some([dt, dv]) = k1.in_tangent {
        return (dt.clamp(0.0, seg_dt), dv);
    }
    let dt = seg_dt / 3.0;
    let dv = if right_idx + 1 < keys.len() {
        let prev = &keys[left_idx];
        let next = &keys[right_idx + 1];
        let span = next.time - prev.time;
        if span > 0.0 {
            ((next.value - prev.value) / span) * dt
        } else {
            0.0
        }
    } else {
        0.0
    };
    (dt, dv)
}

fn eval_cubic(p0: f64, p1: f64, p2: f64, p3: f64, u: f64) -> f64 {
    let inv = 1.0 - u;
    let inv2 = inv * inv;
    let u2 = u * u;
    inv2 * inv * p0 + 3.0 * inv2 * u * p1 + 3.0 * inv * u2 * p2 + u2 * u * p3
}

/// Solves `t(u) = target_t` on `u in [0, 1]` using bisection.
/// Because `0 <= dt_out <= seg_dt` and `0 <= dt_in <= seg_dt`, `t(u)` is monotonically non-decreasing.
fn solve_bezier_u(p0t: f64, p1t: f64, p2t: f64, p3t: f64, target_t: f64) -> f64 {
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    let mut mid = (target_t - p0t) / (p3t - p0t);
    for _ in 0..64 {
        let current = eval_cubic(p0t, p1t, p2t, p3t, mid);
        let err = current - target_t;
        if libm::fabs(err) <= 1e-12 || (hi - lo) <= 1e-15 {
            return mid;
        }
        if err < 0.0 {
            lo = mid;
        } else {
            hi = mid;
        }
        mid = 0.5 * (lo + hi);
    }
    mid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kf(time: f64, value: f64, interpolation: Interpolation) -> Keyframe {
        Keyframe {
            time,
            value,
            interpolation,
            in_tangent: None,
            out_tangent: None,
        }
    }

    #[test]
    fn empty_single_constant_and_hold() {
        let empty = Channel::default();
        assert_eq!(sample_channel(&empty, 0.0).unwrap(), None);

        let single = Channel {
            extrapolation: Extrapolation::Cycle,
            keys: vec![kf(2.0, 7.5, Interpolation::Linear)],
        };
        assert_eq!(sample_channel(&single, -10.0).unwrap(), Some(7.5));
        assert_eq!(sample_channel(&single, 100.0).unwrap(), Some(7.5));

        let ch = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 1.0, Interpolation::Constant),
                kf(2.0, 9.0, Interpolation::Constant),
            ],
        };
        assert_eq!(sample_channel(&ch, -1.0).unwrap(), Some(1.0));
        assert_eq!(sample_channel(&ch, 1.999).unwrap(), Some(1.0));
        assert_eq!(sample_channel(&ch, 2.0).unwrap(), Some(9.0));
        assert_eq!(sample_channel(&ch, 5.0).unwrap(), Some(9.0));
        assert!(sample_channel(&ch, f64::NAN).is_err());
    }

    #[test]
    fn linear_bezier_auto_and_explicit_tangents() {
        let linear = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 0.0, Interpolation::Linear),
                kf(1.0, 10.0, Interpolation::Linear),
            ],
        };
        let v = sample_channel(&linear, 0.25).unwrap().unwrap();
        assert!((v - 2.5).abs() <= 1e-12);

        let bezier_auto = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 0.0, Interpolation::Bezier),
                kf(1.0, 10.0, Interpolation::Bezier),
            ],
        };
        let vb = sample_channel(&bezier_auto, 0.25).unwrap().unwrap();
        assert!((vb - 1.5625).abs() <= 1e-12, "got {vb}");

        let bezier_three = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 0.0, Interpolation::Bezier),
                kf(1.0, 2.0, Interpolation::Bezier),
                kf(2.0, 0.0, Interpolation::Bezier),
            ],
        };
        let vm = sample_channel(&bezier_three, 1.0).unwrap().unwrap();
        assert!((vm - 2.0).abs() <= 1e-12);
        let v_mid = sample_channel(&bezier_three, 0.5).unwrap().unwrap();
        assert!(v_mid.is_finite());

        // Non-uniform handles clamped into [0, seg_dt] stay monotonic and finite.
        let clamped = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                Keyframe {
                    time: 0.0,
                    value: 0.0,
                    interpolation: Interpolation::Bezier,
                    in_tangent: None,
                    out_tangent: Some([5.0, 0.0]),
                },
                Keyframe {
                    time: 1.0,
                    value: 4.0,
                    interpolation: Interpolation::Bezier,
                    in_tangent: Some([-1.0, 0.0]),
                    out_tangent: None,
                },
            ],
        };
        let vc = sample_channel(&clamped, 0.5).unwrap().unwrap();
        assert!(vc.is_finite() && (0.0..=4.0).contains(&vc), "got {vc}");
    }

    #[test]
    fn cycle_and_cycle_offset_forward_and_backward() {
        let keys = vec![
            kf(1.0, 2.0, Interpolation::Linear),
            kf(3.0, 6.0, Interpolation::Linear),
        ];
        let cyc = Channel {
            extrapolation: Extrapolation::Cycle,
            keys: keys.clone(),
        };
        let v0 = sample_channel(&cyc, 1.5).unwrap().unwrap();
        let vp = sample_channel(&cyc, 1.5 + 3.0 * 2.0).unwrap().unwrap();
        let vn = sample_channel(&cyc, 1.5 - 2.0 * 2.0).unwrap().unwrap();
        assert!((v0 - vp).abs() < 1e-12);
        assert!((v0 - vn).abs() < 1e-12);

        let off = Channel {
            extrapolation: Extrapolation::CycleOffset,
            keys,
        };
        let o0 = sample_channel(&off, 1.5).unwrap().unwrap();
        let op = sample_channel(&off, 1.5 + 3.0 * 2.0).unwrap().unwrap();
        let on = sample_channel(&off, 1.5 - 2.0 * 2.0).unwrap().unwrap();
        assert!(((op - o0) - 12.0).abs() < 1e-12);
        assert!(((on - o0) + 8.0).abs() < 1e-12);
    }

    #[test]
    fn quaternion_shortest_arc_and_normalization() {
        let make = |vals: [f64; 2]| Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, vals[0], Interpolation::Linear),
                kf(1.0, vals[1], Interpolation::Linear),
            ],
        };
        // Opposite hemisphere representations of identity rotation.
        let cx = make([0.0, 0.0]);
        let cy = make([0.0, 0.0]);
        let cz = make([0.0, 0.0]);
        let cw = make([1.0, -1.0]);
        let q = sample_quaternion(
            [Some(&cx), Some(&cy), Some(&cz), Some(&cw)],
            [0.0, 0.0, 0.0, 1.0],
            0.5,
        )
        .unwrap();
        let len = libm::sqrt(q.iter().map(|v| v * v).sum::<f64>());
        assert!((len - 1.0).abs() < 1e-12);
        assert!((q[3].abs() - 1.0).abs() < 1e-12, "got {q:?}");

        // Zero-length resting quaternion fails cleanly.
        assert_eq!(
            sample_quaternion([None, None, None, None], [0.0; 4], 0.0)
                .unwrap_err()
                .code,
            Code::AnimValueNotFinite
        );

        // Single-key quaternion sampling and non-flipped multi-key path.
        let single_w = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![kf(0.0, 1.0, Interpolation::Linear)],
        };
        let q1 = sample_quaternion(
            [None, None, None, Some(&single_w)],
            [0.0, 0.0, 0.0, 1.0],
            0.0,
        )
        .unwrap();
        assert!((q1[3] - 1.0).abs() < 1e-12);

        let same_w = make([1.0, 1.0]);
        let q2 = sample_quaternion([None, None, None, Some(&same_w)], [0.0, 0.0, 0.0, 1.0], 0.5)
            .unwrap();
        assert!((q2[3] - 1.0).abs() < 1e-12);
    }

    #[test]
    fn zero_period_and_overflow_and_bezier_edges() {
        let infinite = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 1e308, Interpolation::Bezier),
                kf(1.0, -1e308, Interpolation::Bezier),
            ],
        };
        let v = sample_channel(&infinite, 0.5).unwrap().unwrap();
        assert!(v.is_finite());

        let huge_tangent = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                Keyframe {
                    time: 0.0,
                    value: f64::MAX,
                    interpolation: Interpolation::Bezier,
                    in_tangent: None,
                    out_tangent: Some([0.3, f64::MAX]),
                },
                kf(1.0, 1.0, Interpolation::Bezier),
            ],
        };
        assert_eq!(
            sample_channel(&huge_tangent, 0.5).unwrap_err().code,
            Code::AnimValueNotFinite
        );

        // Zero-duration segment / zero-period cycle returns first key value cleanly.
        let zero_span = Channel {
            extrapolation: Extrapolation::Cycle,
            keys: vec![
                kf(1.0, 3.0, Interpolation::Linear),
                kf(1.0, 9.0, Interpolation::Linear),
            ],
        };
        assert_eq!(sample_channel(&zero_span, 5.0).unwrap(), Some(3.0));
        assert_eq!(eval_segment(&zero_span.keys, 0, 1, 1.0).unwrap(), 3.0);
        assert_eq!(
            wrap_time(5.0, 1.0, 1.0, 3.0, 9.0, Extrapolation::Cycle).unwrap(),
            (1.0, 0.0)
        );
        // Auto-tangent when surrounding keys share identical timestamp.
        let dup_keys = vec![
            kf(0.0, 0.0, Interpolation::Bezier),
            kf(0.0, 1.0, Interpolation::Bezier),
            kf(0.0, 2.0, Interpolation::Bezier),
            kf(0.0, 3.0, Interpolation::Bezier),
        ];
        assert_eq!(resolve_out_tangent(&dup_keys, 1, 2, 1.0).1, 0.0);
        assert_eq!(resolve_in_tangent(&dup_keys, 1, 2, 1.0).1, 0.0);
    }

    #[test]
    fn regression_overflow_cycle_never_panics() {
        let huge = Channel {
            extrapolation: Extrapolation::Cycle,
            keys: vec![
                kf(-1e308, 0.0, Interpolation::Linear),
                kf(0.9e308, 1.0, Interpolation::Linear),
            ],
        };
        assert_eq!(
            sample_channel(&huge, 1.5e308).unwrap_err().code,
            Code::AnimValueNotFinite
        );
        assert_eq!(
            eval_segment(&huge.keys, 0, 1, 0.0).unwrap_err().code,
            Code::AnimValueNotFinite
        );
    }

    #[test]
    fn regression_quaternion_tangent_flip_and_partial_components() {
        // 2a: Bezier tangent dv must negate on flipped quaternion keyframe.
        let third = 1.0 / 3.0;
        let ch_w = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                Keyframe {
                    time: 0.0,
                    value: 1.0,
                    interpolation: Interpolation::Bezier,
                    in_tangent: None,
                    out_tangent: Some([third, 0.0]),
                },
                Keyframe {
                    time: 1.0,
                    value: -1.0,
                    interpolation: Interpolation::Bezier,
                    in_tangent: Some([third, -3.0]),
                    out_tangent: None,
                },
            ],
        };
        let ch_z = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 0.0, Interpolation::Linear),
                kf(1.0, 0.0, Interpolation::Linear),
            ],
        };
        let q_flip = sample_quaternion(
            [None, None, Some(&ch_z), Some(&ch_w)],
            [0.0, 0.0, 0.0, 1.0],
            0.75,
        )
        .unwrap();
        // Flipping k1 from w=-1, dv_in=-3 to w=+1, dv_in=+3 keeps curve strictly below 1.0 at t=0.75;
        // without negating dv_in, w overshoots > 1.0 (unaligned slope) relative to resting norm.
        let q_aligned = sample_quaternion(
            [
                None,
                None,
                Some(&ch_z),
                Some(&Channel {
                    extrapolation: Extrapolation::Hold,
                    keys: vec![
                        Keyframe {
                            time: 0.0,
                            value: 1.0,
                            interpolation: Interpolation::Bezier,
                            in_tangent: None,
                            out_tangent: Some([third, 0.0]),
                        },
                        Keyframe {
                            time: 1.0,
                            value: 1.0,
                            interpolation: Interpolation::Bezier,
                            in_tangent: Some([third, 3.0]),
                            out_tangent: None,
                        },
                    ],
                }),
            ],
            [0.0, 0.0, 0.0, 1.0],
            0.75,
        )
        .unwrap();
        for c in 0..4 {
            assert!(
                (q_flip[c] - q_aligned[c]).abs() < 1e-12,
                "c={c} {q_flip:?} vs {q_aligned:?}"
            );
        }
        // Directly verify un-normalized scalar flip uses negated dv:
        let ch_x = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                Keyframe {
                    time: 0.0,
                    value: 0.0,
                    interpolation: Interpolation::Bezier,
                    in_tangent: None,
                    out_tangent: Some([third, 0.0]),
                },
                Keyframe {
                    time: 1.0,
                    value: -0.6,
                    interpolation: Interpolation::Bezier,
                    in_tangent: Some([third, -1.8]),
                    out_tangent: None,
                },
            ],
        };
        let ch_w2 = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 1.0, Interpolation::Linear),
                kf(1.0, -0.8, Interpolation::Linear),
            ],
        };
        let q_tan = sample_quaternion(
            [Some(&ch_x), None, None, Some(&ch_w2)],
            [0.0, 0.0, 0.0, 1.0],
            0.75,
        )
        .unwrap();
        // With flipped k1: x(0)=0 -> x(1)=+0.6, dv_in=+1.8, so P2x = 0.6 - 1.8 = -1.2 (same as non-flipped!).
        let ch_x_pos = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                Keyframe {
                    time: 0.0,
                    value: 0.0,
                    interpolation: Interpolation::Bezier,
                    in_tangent: None,
                    out_tangent: Some([third, 0.0]),
                },
                Keyframe {
                    time: 1.0,
                    value: 0.6,
                    interpolation: Interpolation::Bezier,
                    in_tangent: Some([third, 1.8]),
                    out_tangent: None,
                },
            ],
        };
        let ch_w2_pos = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, 1.0, Interpolation::Linear),
                kf(1.0, 0.8, Interpolation::Linear),
            ],
        };
        let q_tan_ref = sample_quaternion(
            [Some(&ch_x_pos), None, None, Some(&ch_w2_pos)],
            [0.0, 0.0, 0.0, 1.0],
            0.75,
        )
        .unwrap();
        for c in 0..4 {
            assert!(
                (q_tan[c] - q_tan_ref[c]).abs() < 1e-12,
                "tangent flip mismatch c={c}: {q_tan:?} vs {q_tan_ref:?}"
            );
        }

        // 2b: Partial-component flip must flip unkeyed resting components too.
        let resting = [0.0, 0.0, 0.3, 0.9539392014169457];
        let only_w = Channel {
            extrapolation: Extrapolation::Hold,
            keys: vec![
                kf(0.0, resting[3], Interpolation::Linear),
                kf(1.0, -resting[3], Interpolation::Linear),
            ],
        };
        let q_partial = sample_quaternion([None, None, None, Some(&only_w)], resting, 1.0).unwrap();
        // Flipping k1 negates all components so k1 becomes [0, 0, -0.3, +0.9539...], not [0, 0, +0.3, +0.9539...].
        assert!(
            (q_partial[2] - (-resting[2])).abs() < 1e-12,
            "expected z={}, got {}",
            -resting[2],
            q_partial[2]
        );
        assert!((q_partial[3] - resting[3]).abs() < 1e-12);
    }
}
