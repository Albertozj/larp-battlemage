//! Capability-probed fallbacks for Intel Arc Alchemist (`Xe-HPG`) and other GPUs
//! lacking `AtomicInt64OnTypedResourceSupported`, `DoublePrecisionFloatShaderOps`,
//! or `BarycentricsSupported` (ported from `inkyde`).
//!
//! None of these paths activate on GPUs that report native support (Battlemage B580,
//! AMD RDNA, NVIDIA), keeping their generated DXIL and shader cache keys untouched.

use super::super::mesh_bary::{BIT_ROWS, TRIANGLE, VERTEX, append, modes};
use super::{
    Attr, Bin, Cast, Inst, Lower, Reg, SigElement, Site, Source, V, Val, Why, flags, host_max_wave,
    need, pred,
};

impl Lower<'_> {
    /// Packed 4x8-bit dot product + 32-bit wrapping accumulate. On Intel IGC,
    /// `@dx.op.dot4AddPacked.i32` with a compile-time constant multiplicand
    /// replicates the low 16 bits into both halves; expand constant operands
    /// into scalar byte ops instead.
    pub(super) fn dot4_add_packed(&mut self, acc: V, a: V, b: V, signed: bool) -> V {
        let c = self.cur;
        if super::host_is_intel() {
            let ka = self.s.m.eval_u32(a, 4);
            let kb = self.s.m.eval_u32(b, 4);
            match (ka, kb) {
                (Some(ca), Some(cb)) => {
                    let mut sum = 0u32;
                    for i in 0..4u32 {
                        let ba = (ca >> (i * 8)) & 0xFF;
                        let bb = (cb >> (i * 8)) & 0xFF;
                        let prod = if signed {
                            i32::from(ba as i8).wrapping_mul(i32::from(bb as i8)) as u32
                        } else {
                            ba.wrapping_mul(bb)
                        };
                        sum = sum.wrapping_add(prod);
                    }
                    return if sum == 0 {
                        acc
                    } else {
                        let k = self.s.m.i32(sum);
                        self.s.m.bin(c, Bin::Add, acc, k)
                    };
                }
                (Some(k), None) | (None, Some(k)) => {
                    let x = if ka.is_some() { b } else { a };
                    let mut res = acc;
                    let k24 = self.s.m.i32(24);
                    let mask_ff = self.s.m.i32(0xFF);
                    for i in 0..4u32 {
                        let raw = (k >> (i * 8)) & 0xFF;
                        if raw == 0 {
                            continue;
                        }
                        let lane = if signed {
                            let sh = 24 - i * 8;
                            let shifted = if sh == 0 {
                                x
                            } else {
                                let s = self.s.m.i32(sh);
                                self.s.m.bin(c, Bin::Shl, x, s)
                            };
                            self.s.m.bin(c, Bin::AShr, shifted, k24)
                        } else {
                            let shifted = if i == 0 {
                                x
                            } else {
                                let s = self.s.m.i32(i * 8);
                                self.s.m.bin(c, Bin::LShr, x, s)
                            };
                            if i == 3 {
                                shifted
                            } else {
                                self.s.m.bin(c, Bin::And, shifted, mask_ff)
                            }
                        };
                        res = if signed {
                            let w = i32::from(raw as i8);
                            match w {
                                1 => self.s.m.bin(c, Bin::Add, res, lane),
                                -1 => self.s.m.bin(c, Bin::Sub, res, lane),
                                _ => {
                                    let kw = self.s.m.i32(w as u32);
                                    let term = self.s.m.bin(c, Bin::Mul, lane, kw);
                                    self.s.m.bin(c, Bin::Add, res, term)
                                }
                            }
                        } else if raw == 1 {
                            self.s.m.bin(c, Bin::Add, res, lane)
                        } else {
                            let kw = self.s.m.i32(raw);
                            let term = self.s.m.bin(c, Bin::Mul, lane, kw);
                            self.s.m.bin(c, Bin::Add, res, term)
                        };
                    }
                    return res;
                }
                (None, None) => {}
            }
        }
        let i32_ty = self.s.t.i32;
        let opcode = if signed { 163 } else { 164 };
        self.s
            .op(c, "dot4AddPacked.i32", Attr::ReadNone, i32_ty, opcode, &[acc, a, b])
    }

    /// Lowering for 64-bit typed UAV image atomics when the host lacks
    /// `AtomicInt64OnTypedResourceSupported`. Pixel shaders use an `R32G32_UINT`
    /// Rasterizer-Ordered View (`ROV`) so per-pixel updates execute atomically
    /// in primitive order; compute shaders use typed UAV load/modify/store.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn image_atomic64_fallback(
        &mut self,
        inst: &Inst,
        site: Site,
        src: &Source,
        kind: u32,
        op: &str,
        compare: bool,
        cs: &[V],
        vals: &[V],
        original: V,
        value: V,
        reg: u8,
        glc: bool,
        guard: Option<V>,
    ) -> Result<(), Why> {
        let i32t = self.s.t.i32;
        let res_ret_i32 = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
        let rov_flag = if self.s.pixel { 0x2000 } else { 0 };
        let h = self.handle(site, src, false, (kind | 0x1000 | rov_flag, 0x205))?;
        self.s.flags |= flags::INT64 | flags::TYPED_UAV_LOADS;
        if self.s.pixel {
            self.s.flags |= flags::ROVS;
        }
        let comparand = compare.then(|| self.join64(vals[2], vals[3]));
        let at = self.begin_guarded(guard);
        let c = self.cur;
        let iu = self.s.m.undef(i32t);
        let mut load_args = vec![h, iu];
        load_args.extend_from_slice(cs);
        load_args.extend([iu, iu, iu]);
        let r = self
            .s
            .op(c, "textureLoad.i32", Attr::ReadOnly, res_ret_i32, 66, &load_args);
        let lo = self.s.m.extract(c, r, 0);
        let hi = self.s.m.extract(c, r, 1);
        let old = self.join64(lo, hi);
        let c = self.cur;
        let new = match (op, comparand) {
            ("add" | "sub", _) => self.s.m.bin(c, Bin::Add, old, value),
            ("and", _) => self.s.m.bin(c, Bin::And, old, value),
            ("or", _) => self.s.m.bin(c, Bin::Or, old, value),
            ("xor", _) => self.s.m.bin(c, Bin::Xor, old, value),
            ("smin" | "smax" | "umin" | "umax", _) => {
                let keep_old = match op {
                    "smin" => pred::SLT,
                    "smax" => pred::SGT,
                    "umin" => pred::IULT,
                    _ => pred::IUGT,
                };
                let keep = self.s.m.cmp(c, keep_old, old, value);
                self.s.m.select(c, keep, old, value)
            }
            ("swap", _) => value,
            (_, Some(cmp_val)) => {
                let same = self.s.m.cmp(c, pred::EQ, old, cmp_val);
                self.s.m.select(c, same, value, old)
            }
            _ => return Err("an image atomic"),
        };
        let (new_lo, new_hi) = self.split64(new);
        let c = self.cur;
        let mut store_args = vec![h];
        store_args.extend_from_slice(cs);
        store_args.extend([new_lo, new_hi, new_lo, new_lo]);
        store_args.push(self.s.m.i8(0xF));
        let void = self.s.t.void;
        self.s
            .op(c, "textureStore.i32", Attr::NoUnwind, void, 67, &store_args);
        if glc {
            let old = self.end_guarded(at, &[(old, original)])[0];
            let (lo, hi) = self.split64(old);
            self.write(inst, Reg::V(reg), lo, None);
            self.write(inst, Reg::V(reg + 1), hi, None);
        } else {
            self.end_guarded(at, &[]);
        }
        Ok(())
    }

    /// Leading-zero count (`0..=63`) for a non-zero `u64` value `x`.
    fn clz64_nonzero(&mut self, x: V) -> V {
        let (lo, hi) = self.split64(x);
        let c = self.cur;
        let i32t = self.s.t.i32;
        let z = self.s.m.i32(0);
        let k32 = self.s.m.i32(32);
        let hi_nz = self.s.m.cmp(c, pred::NE, hi, z);
        let clz_hi = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 33, &[hi]);
        let clz_lo = self.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 33, &[lo]);
        let clz_lo_total = self.s.m.bin(c, Bin::Add, clz_lo, k32);
        self.s.m.select(c, hi_nz, clz_hi, clz_lo_total)
    }

    /// Shifts unsigned 64-bit `x` right by `shift` (`>= 0`, `i32`), folding any
    /// discarded non-zero bits into bit 0 (sticky bit).
    fn shr64_sticky(&mut self, x: V, shift: V) -> V {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let z32 = self.s.m.i32(0);
        let k60 = self.s.m.i32(60);
        let k64 = self.s.m.i32(64);
        let z64 = self.s.m.int_const(i64t, 0);
        let one64 = self.s.m.int_const(i64t, 1);

        let is_zero_shift = self.s.m.cmp(c, pred::EQ, shift, z32);
        let is_huge_shift = self.s.m.cmp(c, pred::IUGE, shift, k60);

        let k1 = self.s.m.i32(1);
        let k59 = self.s.m.i32(59);
        let lt1 = self.s.m.cmp(c, pred::IULT, shift, k1);
        let sh = self.s.m.select(c, lt1, k1, shift);
        let gt59 = self.s.m.cmp(c, pred::IUGT, sh, k59);
        let sh = self.s.m.select(c, gt59, k59, sh);
        let inv = self.s.m.bin(c, Bin::Sub, k64, sh);

        let sh64 = self.s.m.cast(c, Cast::ZExt, sh, i64t);
        let inv64 = self.s.m.cast(c, Cast::ZExt, inv, i64t);
        let shifted = self.s.m.bin(c, Bin::LShr, x, sh64);
        let lost = self.s.m.bin(c, Bin::Shl, x, inv64);
        let lost_nz = self.s.m.cmp(c, pred::NE, lost, z64);
        let sticky = self.s.m.select(c, lost_nz, one64, z64);
        let mid_res = self.s.m.bin(c, Bin::Or, shifted, sticky);

        let x_nz = self.s.m.cmp(c, pred::NE, x, z64);
        let huge_res = self.s.m.select(c, x_nz, one64, z64);

        let res = self.s.m.select(c, is_huge_shift, huge_res, mid_res);
        self.s.m.select(c, is_zero_shift, x, res)
    }

    /// Normalizes and rounds a non-zero unsigned 64-bit significand `raw` (with
    /// bit 55 at biased exponent `exp_at_55` and bits `2..=0` as GRS) into IEEE-754 `f64`.
    fn pack_f64_grs(&mut self, sign64: V, exp_at_55: V, raw: V) -> V {
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let clz = self.clz64_nonzero(raw);
        let z32 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let k63 = self.s.m.i32(63);
        let k55 = self.s.m.i32(55);
        let msb = self.s.m.bin(c, Bin::Sub, k63, clz);
        let delta = self.s.m.bin(c, Bin::Sub, msb, k55);
        let target_exp = self.s.m.bin(c, Bin::Add, exp_at_55, delta);

        let gt55 = self.s.m.cmp(c, pred::SGT, msb, k55);
        let rsh = self.s.m.bin(c, Bin::Sub, msb, k55);
        let rsh_clamped = self.s.m.select(c, gt55, rsh, z32);
        let norm_shr = self.shr64_sticky(raw, rsh_clamped);

        let lt55 = self.s.m.cmp(c, pred::SLT, msb, k55);
        let lsh = self.s.m.bin(c, Bin::Sub, k55, msb);
        let lsh_ok = self.s.m.cmp(c, pred::IULT, lsh, k55);
        let lsh_safe = self.s.m.select(c, lsh_ok, lsh, k55);
        let lsh_safe = self.s.m.select(c, lt55, lsh_safe, z32);
        let lsh64 = self.s.m.cast(c, Cast::ZExt, lsh_safe, i64t);
        let norm_shl = self.s.m.bin(c, Bin::Shl, raw, lsh64);
        let norm_sig = self.s.m.select(c, gt55, norm_shr, norm_shl);

        let exp_gt1 = self.s.m.cmp(c, pred::SGT, exp_at_55, k1);
        let sub_lsh = self.s.m.bin(c, Bin::Sub, exp_at_55, k1);
        let sub_lsh_ok = self.s.m.cmp(c, pred::IULT, sub_lsh, k55);
        let sub_lsh_safe = self.s.m.select(c, sub_lsh_ok, sub_lsh, k55);
        let sub_lsh_safe = self.s.m.select(c, exp_gt1, sub_lsh_safe, z32);
        let sub_lsh64 = self.s.m.cast(c, Cast::ZExt, sub_lsh_safe, i64t);
        let sub_left = self.s.m.bin(c, Bin::Shl, raw, sub_lsh64);

        let sub_rsh = self.s.m.bin(c, Bin::Sub, k1, exp_at_55);
        let sub_rsh_safe = self.s.m.select(c, exp_gt1, z32, sub_rsh);
        let sub_right = self.shr64_sticky(raw, sub_rsh_safe);
        let sub_sig = self.s.m.select(c, exp_gt1, sub_left, sub_right);

        let is_sub = self.s.m.cmp(c, pred::SLE, target_exp, z32);
        let sig56 = self.s.m.select(c, is_sub, sub_sig, norm_sig);

        let k3_64 = self.s.m.int_const(i64t, 3);
        let k7_64 = self.s.m.int_const(i64t, 7);
        let k4_64 = self.s.m.int_const(i64t, 4);
        let k1_64 = self.s.m.int_const(i64t, 1);
        let z64 = self.s.m.int_const(i64t, 0);
        let rem = self.s.m.bin(c, Bin::And, sig56, k7_64);
        let body = self.s.m.bin(c, Bin::LShr, sig56, k3_64);
        let gt_half = self.s.m.cmp(c, pred::IUGT, rem, k4_64);
        let eq_half = self.s.m.cmp(c, pred::EQ, rem, k4_64);
        let lsb = self.s.m.bin(c, Bin::And, body, k1_64);
        let is_odd = self.s.m.cmp(c, pred::NE, lsb, z64);
        let tie_even = self.s.m.bin(c, Bin::And, eq_half, is_odd);
        let round_up = self.s.m.bin(c, Bin::Or, gt_half, tie_even);
        let inc = self.s.m.select(c, round_up, k1_64, z64);
        let rounded = self.s.m.bin(c, Bin::Add, body, inc);

        let exp_m1 = self.s.m.bin(c, Bin::Sub, target_exp, k1);
        let exp_m1_pos = self.s.m.select(c, is_sub, z32, exp_m1);
        let exp_m1_64 = self.s.m.cast(c, Cast::ZExt, exp_m1_pos, i64t);
        let k52_64 = self.s.m.int_const(i64t, 52);
        let exp_bits = self.s.m.bin(c, Bin::Shl, exp_m1_64, k52_64);
        let finite_mag = self.s.m.bin(c, Bin::Add, rounded, exp_bits);

        let k7ff = self.s.m.i32(0x7FF);
        let is_over = self.s.m.cmp(c, pred::SGE, target_exp, k7ff);
        let inf64 = self.s.m.int_const(i64t, 0x7FF0_0000_0000_0000);
        let mag = self.s.m.select(c, is_over, inf64, finite_mag);
        self.s.m.bin(c, Bin::Or, sign64, mag)
    }

    /// IEEE-754 `f64` addition `(alo, ahi) + (blo, bhi)` in exact `i64` arithmetic.
    pub(super) fn f64_add_soft(&mut self, alo: V, ahi: V, blo: V, bhi: V) -> (V, V) {
        self.s.flags |= flags::INT64;
        let a = self.join64(alo, ahi);
        let b = self.join64(blo, bhi);
        let c = self.cur;
        let i64t = self.s.m.int(64);
        let sign_bit = self.s.m.int_const(i64t, 0x8000_0000_0000_0000u64 as i64);
        let abs_mask = self.s.m.int_const(i64t, 0x7FFF_FFFF_FFFF_FFFF);
        let sa = self.s.m.bin(c, Bin::And, a, sign_bit);
        let sb = self.s.m.bin(c, Bin::And, b, sign_bit);
        let abs_a = self.s.m.bin(c, Bin::And, a, abs_mask);
        let abs_b = self.s.m.bin(c, Bin::And, b, abs_mask);

        let swap = self.s.m.cmp(c, pred::IULT, abs_a, abs_b);
        let mag_x = self.s.m.select(c, swap, abs_b, abs_a);
        let sx = self.s.m.select(c, swap, sb, sa);
        let mag_y = self.s.m.select(c, swap, abs_a, abs_b);
        let sy = self.s.m.select(c, swap, sa, sb);

        let k52 = self.s.m.int_const(i64t, 52);
        let frac_mask = self.s.m.int_const(i64t, 0x000F_FFFF_FFFF_FFFF);
        let imp_bit = self.s.m.int_const(i64t, 0x0010_0000_0000_0000);
        let k3 = self.s.m.int_const(i64t, 3);
        let k8 = self.s.m.int_const(i64t, 8);
        let z64 = self.s.m.int_const(i64t, 0);
        let i32t = self.s.t.i32;

        let ex64 = self.s.m.bin(c, Bin::LShr, mag_x, k52);
        let ey64 = self.s.m.bin(c, Bin::LShr, mag_y, k52);
        let ex = self.s.m.cast(c, Cast::Trunc, ex64, i32t);
        let ey = self.s.m.cast(c, Cast::Trunc, ey64, i32t);
        let fx = self.s.m.bin(c, Bin::And, mag_x, frac_mask);
        let fy = self.s.m.bin(c, Bin::And, mag_y, frac_mask);

        let z32 = self.s.m.i32(0);
        let k1 = self.s.m.i32(1);
        let ex_z = self.s.m.cmp(c, pred::EQ, ex, z32);
        let ey_z = self.s.m.cmp(c, pred::EQ, ey, z32);
        let fx_imp = self.s.m.bin(c, Bin::Or, fx, imp_bit);
        let fy_imp = self.s.m.bin(c, Bin::Or, fy, imp_bit);
        let sig_x = self.s.m.select(c, ex_z, fx, fx_imp);
        let sig_y = self.s.m.select(c, ey_z, fy, fy_imp);
        let mx = self.s.m.bin(c, Bin::Shl, sig_x, k3);
        let my = self.s.m.bin(c, Bin::Shl, sig_y, k3);
        let eff_ex = self.s.m.select(c, ex_z, k1, ex);
        let eff_ey = self.s.m.select(c, ey_z, k1, ey);
        let diff = self.s.m.bin(c, Bin::Sub, eff_ex, eff_ey);

        let my_aligned = self.shr64_sticky(my, diff);
        let same_sign = self.s.m.cmp(c, pred::EQ, sx, sy);
        let added = self.s.m.bin(c, Bin::Add, mx, my_aligned);
        let subbed = self.s.m.bin(c, Bin::Sub, mx, my_aligned);
        let raw = self.s.m.select(c, same_sign, added, subbed);

        let raw_zero = self.s.m.cmp(c, pred::EQ, raw, z64);
        let safe_raw = self.s.m.select(c, raw_zero, k8, raw);
        let packed = self.pack_f64_grs(sx, eff_ex, safe_raw);
        let both_neg_zero = self.s.m.bin(c, Bin::And, sa, sb);
        let zero_res = self.s.m.select(c, same_sign, both_neg_zero, z64);
        let finite_res = self.s.m.select(c, raw_zero, zero_res, packed);
        let y_zero = self.s.m.cmp(c, pred::EQ, mag_y, z64);
        let x_unchanged = self.s.m.bin(c, Bin::Or, sx, mag_x);
        let x_zero = self.s.m.cmp(c, pred::EQ, mag_x, z64);
        let when_y_zero = self.s.m.select(c, x_zero, zero_res, x_unchanged);
        let finite_res = self.s.m.select(c, y_zero, when_y_zero, finite_res);

        let k7ff = self.s.m.i32(0x7FF);
        let x_special = self.s.m.cmp(c, pred::EQ, ex, k7ff);
        let y_special = self.s.m.cmp(c, pred::EQ, ey, k7ff);
        let x_nan = self.s.m.cmp(c, pred::NE, fx, z64);
        let y_fy_nz = self.s.m.cmp(c, pred::NE, fy, z64);
        let y_nan = self.s.m.bin(c, Bin::And, y_special, y_fy_nz);
        let opp_signs = self.s.m.cmp(c, pred::NE, sx, sy);
        let inf_sub_inf = self.s.m.bin(c, Bin::And, y_special, opp_signs);
        let y_or_inf_nan = self.s.m.bin(c, Bin::Or, y_nan, inf_sub_inf);
        let any_nan = self.s.m.bin(c, Bin::Or, x_nan, y_or_inf_nan);
        let qnan64 = self.s.m.int_const(i64t, 0x7FF8_0000_0000_0000);
        let inf64 = self.s.m.int_const(i64t, 0x7FF0_0000_0000_0000);
        let x_inf = self.s.m.bin(c, Bin::Or, sx, inf64);
        let special_res = self.s.m.select(c, any_nan, qnan64, x_inf);

        let res = self.s.m.select(c, x_special, special_res, finite_res);
        self.split64(res)
    }

    /// Whole-wave `f64` sum without `waveActiveOp.f64` / `flags::DOUBLES`, using
    /// a sparse-safe butterfly reduction and [`Self::f64_add_soft`].
    pub(super) fn wave_sum_f64_soft(&mut self, lo: V, hi: V, high: bool) -> Result<V, Why> {
        self.s.flags |= flags::WAVE_OPS | flags::INT64;
        let c = self.cur;
        let i32t = self.s.t.i32;
        let lane = self.s.op(c, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let zero = self.s.m.i32(0);
        let four = self.s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let yes = self.s.m.bool(true);
        let ballot = self.s.op(c, "waveActiveBallot", Attr::NoUnwind, four, 116, &[yes]);
        let (here_lo, here_hi) = (self.s.m.extract(c, ballot, 0), self.s.m.extract(c, ballot, 1));

        let first_pair = |l: &mut Self, vlo: V, vhi: V, base: V, n: u32| -> (V, V) {
            let c = l.cur;
            let (k31, k32) = (l.s.m.i32(31), l.s.m.i32(32));
            let lower = l.s.m.cmp(c, pred::IULT, base, k32);
            let word = l.s.m.select(c, lower, here_lo, here_hi);
            let shift = l.s.m.bin(c, Bin::And, base, k31);
            let word = l.s.m.bin(c, Bin::LShr, word, shift);
            let run = l.s.m.i32(if n >= 32 { u32::MAX } else { u32::MAX >> (32 - n) });
            let word = l.s.m.bin(c, Bin::And, word, run);
            let any = l.s.m.cmp(c, pred::NE, word, zero);
            let nth = l.s.op(c, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[word]);
            let from = l.s.m.bin(c, Bin::Add, base, nth);
            let from = l.s.m.select(c, any, from, lane);
            let got_lo = l.read_lane(vlo, from);
            let got_hi = l.read_lane(vhi, from);
            (
                l.s.m.select(c, any, got_lo, zero),
                l.s.m.select(c, any, got_hi, zero),
            )
        };

        let steps = if self.exchange.is_some() || host_max_wave() == 32 { 5 } else { 6 };
        let (mut r_lo, mut r_hi) = (lo, hi);
        for step in 0..steps {
            let c = self.cur;
            let bit = self.s.m.i32(1 << step);
            let run = self.s.m.i32(!((1 << step) - 1));
            let partner = self.s.m.bin(c, Bin::Xor, lane, bit);
            let partner = self.s.m.bin(c, Bin::And, partner, run);
            let (p_lo, p_hi) = first_pair(self, r_lo, r_hi, partner, 1 << step);
            (r_lo, r_hi) = self.f64_add_soft(r_lo, r_hi, p_lo, p_hi);
        }
        (r_lo, r_hi) = first_pair(self, r_lo, r_hi, zero, if steps == 5 { 32 } else { 64 });
        if self.exchange.is_some() {
            if !self.all_lanes(self.cur_ir) {
                need(self.cur_ir);
                return Err("a wave reduction where not every lane runs");
            }
            let (lo0, lo1) = self.exchange_halves(self.cur, r_lo);
            let (hi0, hi1) = self.exchange_halves(self.cur, r_hi);
            (r_lo, r_hi) = self.f64_add_soft(lo0, hi0, lo1, hi1);
        }
        Ok(if high { r_hi } else { r_lo })
    }

    /// Declares mesh vertex-bit and primitive-triangle outputs for hosts without
    /// hardware `SV_Barycentrics`.
    pub(super) fn mesh_bary_outputs(&mut self) -> Result<Vec<usize>, Why> {
        let mut elements = Vec::new();
        if modes().next().is_some() {
            super::super::mesh_link::free_dead_rows(&mut self.s.outputs, &mut self.s.prims);
        }
        let full = "mesh barycentrics exceed the output signature limits";
        for mode in modes() {
            for (row, cols) in BIT_ROWS.into_iter().enumerate() {
                elements.push(
                    append(
                        &mut self.s.outputs,
                        VERTEX,
                        semantic_index(mode, row),
                        2,
                        cols,
                    )
                    .ok_or(full)?,
                );
            }
        }
        if !elements.is_empty() {
            self.mesh_triangle = Some(append(&mut self.s.prims, TRIANGLE, 0, 1, 1).ok_or(full)?);
            let rows = |els: &[SigElement]| {
                let mut used: Vec<u32> = els.iter().filter_map(|e| e.row).collect();
                used.sort_unstable();
                used.dedup();
                used.len() as u32
            };
            if rows(&self.s.prims) + rows(&self.s.outputs) > 32 {
                return Err(full);
            }
        }
        Ok(elements)
    }

    /// Emits the 7 bits of `vertex` into `ARC_MESH_VERTEX_BITS` for each active
    /// barycentric interpolation mode.
    pub(super) fn emit_mesh_vertex_bits(
        &mut self,
        elements: &[usize],
        vertex: V,
        limit: V,
        needs_guard: bool,
    ) {
        if elements.is_empty() {
            return;
        }
        let guard = needs_guard.then(|| self.s.m.cmp(self.cur, pred::IULT, vertex, limit));
        let at = self.begin_guarded(guard);
        let c = self.cur;
        let one = self.s.m.i32(1);
        let bits: [V; 7] = std::array::from_fn(|bit| {
            let shift = self.s.m.i32(bit as u32);
            let x = self.s.m.bin(c, Bin::LShr, vertex, shift);
            let x = self.s.m.bin(c, Bin::And, x, one);
            self.s.m.cast(c, Cast::UiToFp, x, self.s.t.f32)
        });
        let row = self.s.m.i32(0);
        for pair in elements.chunks_exact(2) {
            for (id, columns) in [(pair[0], &bits[..4]), (pair[1], &bits[4..])] {
                let id = self.s.m.i32(id as u32);
                for (col, &value) in columns.iter().enumerate() {
                    let col = self.s.m.i8(col as u8);
                    self.s.op(
                        c,
                        "storeVertexOutput.f32",
                        Attr::NoUnwind,
                        self.s.t.void,
                        171,
                        &[id, row, col, value, vertex],
                    );
                }
            }
        }
        self.end_guarded(at, &[]);
    }

    /// Packs triangle corner indices `[i, j, k]` into the flat `ARC_MESH_TRIANGLE`
    /// primitive output.
    pub(super) fn emit_mesh_triangle(&mut self, primitive: V, [i, j, k]: [V; 3]) {
        let Some(id) = self.mesh_triangle else { return };
        let c = self.cur;
        let (b8, b16) = (self.s.m.i32(8), self.s.m.i32(16));
        let j = self.s.m.bin(c, Bin::Shl, j, b8);
        let k = self.s.m.bin(c, Bin::Shl, k, b16);
        let ij = self.s.m.bin(c, Bin::Or, i, j);
        let packed = self.s.m.bin(c, Bin::Or, ij, k);
        let (id, row, col) = (self.s.m.i32(id as u32), self.s.m.i32(0), self.s.m.i8(0));
        self.s.op(
            c,
            "storePrimitiveOutput.i32",
            Attr::NoUnwind,
            self.s.t.void,
            172,
            &[id, row, col, packed, primitive],
        );
    }

    /// Reconstructs `(w1, w2)` barycentric weights in a pixel shader from flat
    /// `ARC_MESH_TRIANGLE` and interpolated `ARC_MESH_VERTEX_BITS`.
    pub(super) fn mesh_barycentric(&mut self, mode: u8) -> Result<[V; 2], Why> {
        if let Some(weights) = self.mesh_weights[usize::from(mode)] {
            return Ok(weights);
        }
        let full = "mesh barycentrics exceed the pixel input signature limits";
        let flat = match self.s.inputs.iter().position(|e| e.name == TRIANGLE) {
            Some(id) => id,
            None => append(&mut self.s.inputs, TRIANGLE, 0, 1, 1).ok_or(full)?,
        };
        let Val::I32(packed) = self.load_any_input(flat, 0) else {
            unreachable!()
        };
        let e = self.s.entry;
        let mask = self.s.m.i32(0x7f);
        let vertices: [V; 3] = std::array::from_fn(|index| {
            let shift = self.s.m.i32(index as u32 * 8);
            let byte = self.s.m.bin(e, Bin::LShr, packed, shift);
            self.s.m.bin(e, Bin::And, byte, mask)
        });
        let mut samples = Vec::new();
        for (row, cols) in BIT_ROWS.into_iter().enumerate() {
            let id = append(
                &mut self.s.inputs,
                VERTEX,
                semantic_index(mode, row),
                mode,
                cols,
            )
            .ok_or(full)?;
            for col in 0..cols {
                let Val::I32(bits) = self.load_any_input(id, col) else {
                    unreachable!()
                };
                samples.push(self.s.m.cast(e, Cast::Bitcast, bits, self.s.t.f32));
            }
        }

        let z = self.s.m.i32(0);
        let zero = self.s.m.f32(0);
        let one = self.s.m.f32(1.0_f32.to_bits());
        let local = |this: &mut Self, i: usize| {
            let m = &mut this.s.m;
            let vertex = vertices[i];
            let a = m.bin(e, Bin::Xor, vertex, vertices[(i + 1) % 3]);
            let b = m.bin(e, Bin::Xor, vertex, vertices[(i + 2) % 3]);
            let different = m.bin(e, Bin::And, a, b);
            let neg = m.bin(e, Bin::Sub, z, different);
            let bit = m.bin(e, Bin::And, different, neg);
            let sample = samples
                .iter()
                .enumerate()
                .fold(zero, |prior, (n, &sample)| {
                    let flag = m.i32(1 << n);
                    let take = m.cmp(e, pred::EQ, bit, flag);
                    m.select(e, take, sample, prior)
                });
            let polarity = m.bin(e, Bin::And, vertex, bit);
            let positive = m.cmp(e, pred::NE, polarity, z);
            let complement = m.bin(e, Bin::Sub, one, sample);
            (
                m.cmp(e, pred::NE, bit, z),
                m.select(e, positive, sample, complement),
            )
        };
        let weights = [0, 1, 2].map(|i| local(self, i));
        let result = [1, 2].map(|i| {
            let m = &mut self.s.m;
            let remaining = m.bin(e, Bin::Sub, one, weights[(i + 1) % 3].1);
            let remaining = m.bin(e, Bin::Sub, remaining, weights[(i + 2) % 3].1);
            let f = m.select(e, weights[i].0, weights[i].1, remaining);
            m.cast(e, Cast::Bitcast, f, self.s.t.i32)
        });
        self.mesh_weights[usize::from(mode)] = Some(result);
        Ok(result)
    }
}

fn semantic_index(mode: u8, row: usize) -> u32 {
    u32::from(mode) * 2 + row as u32
}
