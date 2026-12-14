//! The programs `replace_vs_translation` knows: each one's views as its console program reads
//! them (table, byte, kind, from its used-resource list and its translation's `.ll`), the cases
//! its replacement must agree with the translation in, and where the console allows them to
//! differ. Adding a program: describe every table entry `larp shader-info` lists for it (the
//! harness refuses a description that misses one or gets a buffer's stride wrong), fill what the
//! program reads with values of the kind it reads, and give cases for every branch on a
//! constant.

use windows::Win32::Graphics::Dxgi::Common::*;

use super::harness::{Case, Expect, Fill, Inputs, Kind, Outputs, Program, Rng, View};

pub fn all() -> Vec<Program> {
    vec![eae3498e6553afa8(), c0c028454b58543f0(), fd46520032208bed()]
}

pub fn named(hash: &str) -> Program {
    all()
        .into_iter()
        .find(|p| p.hash == hash)
        .unwrap_or_else(|| panic!("{hash}: no description in replace_vs_translation/programs.rs"))
}

fn view(name: &'static str, table: u8, byte: u32, kind: Kind, fill: Fill) -> View {
    View { name, table, byte, kind, fill }
}

fn tex2d(format: DXGI_FORMAT, width: u32, height: u32, uav: bool) -> Kind {
    Kind::Tex2d { format, width, height, uav }
}

// ---------------------------------------------------------------------------------------------
// eae3498e6553afa8: the tile classification counts (the template replacement; README).

/// Groups of 1024 tiles; 2 a frame in the street scene.
pub fn eae3498e6553afa8() -> Program {
    let views = vec![
        // Tile words: element 2 * count + t, its x as bits.
        view("tile words", 0, 0x780, Kind::TypedUav { format: DXGI_FORMAT_R32_FLOAT, elements: 16384 }, Fill::Bits),
        // Screen size: the two floats at byte 68.
        view("screen", 1, 0x00, Kind::RawSrv { bytes: 288, stride: 288 }, Fill::Floats(0.0, 4096.0)),
        // Counts: group * 100 + bin * 4.
        view("counts", 1, 0x40, Kind::RawUav { bytes: 512, stride: 100 }, Fill::Bits),
        // x flags (bit 8), y the tile count, z tiles per row.
        view("constants", 1, 0x60, Kind::Constants { bytes: 256 }, Fill::Bits),
    ];
    let base = |name: &str, seed: u64, groups: u32| {
        Case::new(name, seed, [groups, 1, 1])
            .setf("screen", 68, 900.0)
            .setf("screen", 72, 470.0)
            .set("constants", 0, 0x100)
            .set("constants", 4, 1800)
            .set("constants", 8, 60)
    };
    let cases = vec![
        base("1800 tiles, 60 a row, flags bit 8", 1, 2),
        base("flags bit 8 clear", 2, 2).set("constants", 0, 0xffff_feff),
        base("group 1's tile 0 out (count 1000)", 3, 2).set("constants", 4, 1000),
        base("tile 0 of group 0 out (screen 8 x 8)", 4, 2).setf("screen", 68, 8.0).setf("screen", 72, 8.0),
        base("screen edge inside a tile (100.5 x 200.25)", 5, 2)
            .setf("screen", 68, 100.5)
            .setf("screen", 72, 200.25),
        base("0 tiles a row", 6, 2).set("constants", 8, 0),
        base("1 tile a row", 7, 2).set("constants", 8, 1).setf("screen", 72, 40000.0),
        base("3 groups, 3000 tiles", 8, 3)
            .set("constants", 4, 3000)
            .set("constants", 8, 80)
            .setf("screen", 68, 1280.0)
            .setf("screen", 72, 720.0),
        base("constants in the heap view", 9, 2).in_heap(),
        base("raw views shifted 4", 10, 2).shift(4),
        base("raw views shifted 12, constants in the heap view", 11, 2).shift(12).in_heap(),
    ];
    Program {
        hash: "eae3498e6553afa8",
        what: "tile classification counts",
        views,
        root_constants: Vec::new(),
        cases,
        edit: None,
        model: None,
    }
}

// ---------------------------------------------------------------------------------------------
// 0c028454b58543f0: per 16 x 16 tile, which pixels take B over A, and the tile's word.

const W: u32 = 64;
const H: u32 = 48;
const GX: u32 = W / 16;
const GY: u32 = H / 16;

/// The plan's item 1. The translation (`.ll`): thread i of a group is pixel (gx * 16 + (i & 15),
/// gy * 16 + (i >> 4)) (by wave arrival); A at table 0 +0x4a0, B at +0x5a0, both float textures
/// at the pixel; a pixel is flagged when the switch (table 0 +0x8c0 constants, bit 0 of byte
/// 0xe4) is on, B != 0, B > A, its bit (y & 15) of the uint texture at +0x580 (texel (min(w1 - 1,
/// x), min(h1 - 1, y >> 4)), w1 h1 the dwords at byte 900 of +0x140) is clear, and a saturate or
/// 1.0 (dword 136 of table 1 +0xa0 zero) is at least the dither's 0.1 k. Its output (table 1
/// +0x80) is B if flagged, else A. Thread 0 stores the tile's word to the typed view at table 0
/// +0x780, element min(c.z * gy + gx + 2 * c.y, 2^27 - 1) (c table 1 +0xe0): bits 16 up the OR
/// over the console's 4 waves of (any flagged) << 1 | (any mask bit), the mask bit of a pixel
/// being 0 when the dword at byte 0x52c of +0x140 is 1.0, else bit (p & 31) of dword p >> 5 of
/// the raw view at +0x220, p = fptoui(the float at byte 68 of table 1 +0x00) * y + x; bits 0-15
/// ceil(65535 M) (0 for M = 0), M the max of +0 and the flagged B (0 when the switch is off).
pub fn c0c028454b58543f0() -> Program {
    let views = vec![
        // Byte 900: w1, h1 of the uint texture; 1324 the mask switch; 1520, 1532/1536 the dither.
        view("s raw", 0, 0x140, Kind::RawSrv { bytes: 2048, stride: 2048 }, Fill::Bits),
        view("mask bits", 0, 0x220, Kind::RawSrv { bytes: 512, stride: 4 }, Fill::Zero),
        view("A", 0, 0x4a0, tex2d(DXGI_FORMAT_R32_FLOAT, W, H, false), Fill::Floats(0.0, 1.0)),
        view("held bits", 0, 0x580, tex2d(DXGI_FORMAT_R32_UINT, W, H / 16, false), Fill::Bits),
        view("B", 0, 0x5a0, tex2d(DXGI_FORMAT_R32_FLOAT, W, H, false), Fill::Floats(0.0, 1.0)),
        view("tile words", 0, 0x780, Kind::TypedUav { format: DXGI_FORMAT_R32_FLOAT, elements: 4096 }, Fill::Bits),
        view("rows", 0, 0x7a0, Kind::RawUav { bytes: 1024, stride: 1 }, Fill::Bits),
        view("cleared", 0, 0x7e0, tex2d(DXGI_FORMAT_R32_FLOAT, W, H, true), Fill::Bits),
        view("switch", 0, 0x8c0, Kind::Constants { bytes: 256 }, Fill::Bits),
        // Byte 68: the mask's row pitch as a float; 8.. 80: reprojection rows.
        view("p raw", 1, 0x00, Kind::RawSrv { bytes: 288, stride: 288 }, Fill::Floats(0.25, 1.0)),
        view("pairs", 1, 0x20, Kind::RawUav { bytes: 256, stride: 8 }, Fill::Bits),
        view("bins", 1, 0x40, Kind::RawUav { bytes: 1024, stride: 100 }, Fill::Bits),
        view("marked", 1, 0x60, tex2d(DXGI_FORMAT_R32_FLOAT, W, H, true), Fill::Bits),
        view("out", 1, 0x80, tex2d(DXGI_FORMAT_R32_FLOAT, W, H, true), Fill::Bits),
        // Dword 113 (byte 452) a switch; 34 (136) zero for 1.0; 35 (140) 3.0 the wave's choice.
        view("q", 1, 0xa0, Kind::Constants { bytes: 512 }, Fill::Floats(-1.0, 1.0)),
        view("r", 1, 0xc0, Kind::Constants { bytes: 256 }, Fill::Floats(-1.0, 1.0)),
        // c.x bit 16 (the marked value), c.y the count, c.z tiles a row.
        view("c", 1, 0xe0, Kind::Constants { bytes: 256 }, Fill::Bits),
    ];
    let base = |name: &str, seed: u64| {
        Case::new(name, seed, [GX, GY, 1])
            .set("s raw", 900, W)
            .set("s raw", 904, H / 16)
            .set("s raw", 1324, 0x3f80_0001)
            .set("switch", 228, 1)
            .setf("p raw", 68, W as f32)
            .set("q", 452, 1)
            .set("q", 136, 0)
            .setf("q", 140, 3.0)
            .set("c", 0, 0x0001_0000)
            .set("c", 4, 1000)
            .set("c", 8, GX)
    };
    let cases = vec![
        base("tiles of each B pattern, switch on, mask test, c.y 1000", 11),
        base("the same, other seed", 12),
        base("mask switch 1.0 (byte 0x52c)", 13).setf("s raw", 1324, 1.0),
        base("switch off (bit 0 of byte 0xe4 clear)", 14).set("switch", 228, 0),
        base("switch bit 0 clear, the others set", 15).set("switch", 228, 0xffff_fffe),
        base("switch 3 (bit 0 and more)", 16).set("switch", 228, 3),
        base("c.y 1023", 17).set("c", 4, 1023),
        base("c.y 1024", 18).set("c", 4, 1024),
        base("c.y 1100, c.x bit 16 clear", 19).set("c", 4, 1100).set("c", 0, 0xfffe_ffff),
        base("c.y 0", 20).set("c", 4, 0),
        base("no tile has B > A", 21).mode(1),
        base("B > A everywhere", 22).mode(2),
        base("B > A in the rows of the first console wave only", 23).mode(3),
        base("B > A at few pixels", 24).mode(4),
        base("B > A, both negative (max(+0, B))", 25).mode(5),
        base("zeros, negative zeros and denormals", 26).mode(6),
        base("B > A outside the first console wave's rows only", 36).mode(7),
        base("dither path (dword 34 = 1, 35 = 3.0)", 27).set("q", 136, 1),
        base("dither path, wave choice 0.5", 28).set("q", 136, 1).setf("q", 140, 0.5),
        base("dword 113 = 0", 29).set("q", 452, 0).set("q", 136, 1),
        base("uint texture clamped (w1 40, h1 2)", 30).set("s raw", 900, 40).set("s raw", 904, 2),
        base("uint texture w1 0", 31).set("s raw", 900, 0),
        base("constants in the heap view", 32).in_heap(),
        base("raw views shifted 4", 33).shift(4),
        base("raw views shifted 8, constants in the heap view", 34).shift(8).in_heap(),
        base("raw views shifted 12", 35).shift(12),
        // Tile maxima at the conversion's edges: +inf, huge, 65535 B near integers, the smallest
        // normal, denormals (each tile one value; the other flagged pixels negative; a few NaN).
        base("tile maxima: +inf, huge, ceil edges", 37).mode(8),
        base("tile maxima: tiny, normal edge, denormals", 38).mode(9),
        base("tile maxima, dither path", 39).mode(8).set("q", 136, 1),
        base("held bits all set (no pixel flagged)", 40).mode(50),
        base("held bits all clear", 41).mode(51),
        // The dither as the game sets it: small offsets (frac has bits to round).
        base("dither path, offsets 0 0, index 0", 42)
            .set("q", 136, 1)
            .set("s raw", 1532, 0)
            .set("s raw", 1536, 0)
            .set("s raw", 1520, 0),
        base("dither path, offsets 1 2, index 7", 43)
            .set("q", 136, 1)
            .set("s raw", 1532, 1)
            .set("s raw", 1536, 2)
            .set("s raw", 1520, 7),
        base("dither path, offsets 3000 70001", 44)
            .set("q", 136, 1)
            .set("s raw", 1532, 3000)
            .set("s raw", 1536, 70001)
            .set("s raw", 1520, 5),
        // The mask's row pitch converted to u32 at its edges.
        base("mask pitch -5.0", 45).setf("p raw", 68, -5.0),
        base("mask pitch NaN", 46).set("p raw", 68, 0x7fc0_0000),
        base("mask pitch 64.75", 47).setf("p raw", 68, 64.75),
        base("mask pitch 3e9", 48).setf("p raw", 68, 3.0e9),
        base("mask pitch 1e20", 49).setf("p raw", 68, 1.0e20),
        // The wave's choice (q dword 35) converted to i32 at its edges.
        base("wave choice NaN", 50).set("q", 136, 1).set("q", 140, 0x7fc0_0000),
        base("wave choice -3.0", 51).set("q", 136, 1).setf("q", 140, -3.0),
        base("wave choice 3.9999998", 52).set("q", 136, 1).set("q", 140, 0x407f_ffff),
        base("wave choice 2.9999998", 53).set("q", 136, 1).set("q", 140, 0x403f_ffff),
        base("wave choice 1e10", 54).set("q", 136, 1).setf("q", 140, 1.0e10),
        // Tiles a row and the count at their edges.
        base("tiles a row 0", 55).set("c", 8, 0),
        base("tiles a row 0x10000001", 56).set("c", 8, 0x1000_0001),
        base("c.y 0xfffffc01 (no bins)", 57).set("c", 4, 0xffff_fc01),
        base("c.y 0x80000000", 58).set("c", 4, 0x8000_0000),
    ];
    let mut cases = cases;
    cases.extend(random_cases_0c028454(&base));
    // In-context checks that the two programs round each FMad alike (fused or not): constants
    // found per FMad so that its rounding alone decides which of A and B pixels take.
    for op in 0..FMADS {
        cases.push(base(&format!("FMad probe {op} ({})", FMAD_NAMES[op as usize]), 2000 + u64::from(op)).mode(100 + op));
    }
    // Every pixel at a decision of the whole float code (the reciprocal, the legacy multiplies,
    // the bounds, the final scale and the dither too, not only the FMads).
    for n in 0..SWEEPS {
        cases.push(base(&format!("boundary sweep {n}"), 4000 + u64::from(n)).mode(SWEEP_MODE + n));
    }
    Program {
        hash: "0c028454b58543f0",
        what: "B over A per pixel and the tile words",
        views,
        root_constants: Vec::new(),
        cases,
        edit: Some(edit_0c028454),
        model: Some(model_0c028454),
    }
}

/// 24 cases with every switch and constant drawn from the seed (the patterns per tile).
fn random_cases_0c028454(base: &dyn Fn(&str, u64) -> Case) -> Vec<Case> {
    let choices = [3.0f32, 0.5, 2.0, 3.5, -3.0, 0.0];
    (0..24u64)
        .map(|n| {
            let seed = 1000 + n;
            let mut rng = Rng::new(seed ^ 0x5eed_0c02);
            let mut case = base(&format!("random {n}"), seed);
            let mut said = Vec::new();
            if rng.below(6) == 0 {
                case = case.set("switch", 228, rng.next_u32() & !1);
                said.push("switch off".to_owned());
            } else {
                case = case.set("switch", 228, 1 | (rng.next_u32() & !1));
            }
            if rng.below(3) == 0 {
                case = case.setf("s raw", 1324, 1.0);
                said.push("mask off".to_owned());
            }
            case = case.set("c", 0, rng.next_u32()).set("c", 4, rng.below(3000));
            if rng.below(2) == 0 {
                let pick = choices[rng.below(choices.len() as u32) as usize];
                case = case.set("q", 136, 1).setf("q", 140, pick);
                said.push(format!("dither, choice {pick}"));
            }
            if rng.below(2) == 0 {
                case = case.set("q", 452, 0);
                said.push("dword 113 = 0".to_owned());
            }
            if rng.below(2) == 0 {
                let (ox, oy) = (rng.below(1 << 12), rng.below(1 << 12));
                case = case.set("s raw", 1532, ox).set("s raw", 1536, oy).set("s raw", 1520, rng.below(9));
                said.push(format!("offsets {ox} {oy}"));
            }
            if rng.below(4) == 0 {
                let (w1, h1) = (1 + rng.below(W), 1 + rng.below(H / 16));
                case = case.set("s raw", 900, w1).set("s raw", 904, h1);
                said.push(format!("held {w1} x {h1}"));
            }
            let shift = 4 * rng.below(4);
            if shift != 0 {
                case = case.shift(shift);
                said.push(format!("shift {shift}"));
            }
            if rng.below(2) == 0 {
                case = case.in_heap();
                said.push("constants in the heap view".to_owned());
            }
            if rng.below(4) == 0 {
                let mode = 1 + rng.below(9);
                case = case.mode(mode);
                said.push(format!("mode {mode}"));
            }
            case.name = format!("random {n}: {}", if said.is_empty() { "defaults".to_owned() } else { said.join(", ") });
            case
        })
        .collect()
}

/// Tile maxima (modes 8 and 9): each tile's largest flagged B, from the list by the tile's
/// number (mode 9 from the 13th on).
const MAXIMA: [u32; 16] = [
    0x7f80_0000, // +inf
    0x7149_f2ca, // 1e30
    0x4788_b800, // 70000: 65535 B above 2^32
    0x4780_0000, // 65536
    0x477f_ff00, // 65535
    0x3f80_0000, // 1
    0x3f80_0001, // the float after 1: 65535 B just above 65535
    0x3f7f_ffff, // the float before 1
    0x3780_0080, // 1 / 65535
    0x3780_0081, // the float after it
    0x0d8c_b98a, // 8.67e-31
    0x0080_0000, // the smallest normal
    0x0000_0001, // the smallest denormal
    0x007f_ffff, // the largest denormal
    0x3f00_0000, // 0.5
    0x3c80_0000, // 1 / 64
];

/// A and B per tile by pattern (mode 0: each tile its own, by its number and the seed; mode k:
/// every tile pattern k - 1; modes 8, 9 tile maxima; 50 held bits all set, 51 all clear; 100 +
/// n the probe of FMad n; `SWEEP_MODE` + n boundary sweep n); the uint texture a quarter of its
/// bits; the mask sparse.
fn edit_0c028454(prog: &Program, case: &Case, inp: &mut Inputs) {
    if case.mode >= SWEEP_MODE {
        sweep_0c028454(prog, case, inp, case.mode - SWEEP_MODE);
        return;
    }
    if case.mode >= 100 {
        probe_0c028454(prog, case, inp, case.mode - 100);
        return;
    }
    let mut rng = Rng::new(case.seed ^ 0x0c02_8454);
    let (a, b) = (prog.view("A"), prog.view("B"));
    for y in 0..H {
        for x in 0..W {
            let at = ((y * W + x) * 4) as usize;
            let tile = x / 16 + (y / 16) * GX;
            let pattern = match case.mode {
                0 | 51 => (tile + case.seed as u32) % 7,
                50 => 1,
                8 | 9 => 7,
                m => m - 1,
            };
            let base = inp.float(a, at);
            let r = rng.range(1.0 / 64.0, 0.375);
            if pattern == 7 {
                let most = f32::from_bits(MAXIMA[((tile + if case.mode == 9 { 12 } else { 0 }) % 16) as usize]);
                let (av, bv) = match rng.below(16) {
                    0 | 1 => (-base, most),
                    2 => (-base, f32::NAN),
                    3 => (f32::NAN, most),
                    _ => (-base, -base * 0.5),
                };
                inp.setf(a, at, av);
                inp.setf(b, at, bv);
                continue;
            }
            let (av, bv): (f32, f32) = match pattern {
                0 => (base, base),
                1 => (base, base + r),
                2 => (base, if y % 16 < 4 { base + r } else { base - r }),
                3 => (base, if rng.below(12) == 0 { base + r } else { base }),
                4 => (-0.75 - r, -0.25 - r * 0.5),
                // Flagged pixels in console waves 1-3 only: the translation on the B390 drops the
                // tile's flags and maximum then (12-12; the console model keeps them).
                6 => (base, if y % 16 >= 4 && rng.below(4) == 0 { base + r } else { base }),
                _ => match rng.below(10) {
                    0 => (base, 0.0),
                    1 => (base, -0.0),
                    2 => (-base, 0.0),
                    3 => (-base, -0.0),
                    4 => (0.0, f32::from_bits(0x0000_00ff)),
                    5 => (-0.0, f32::from_bits(0x0040_0000)),
                    6 => (f32::from_bits(0x8000_0010), -0.0),
                    7 => (-0.0, 0.0),
                    8 => (base, base + r),
                    _ => (base, base - r),
                },
            };
            inp.setf(a, at, av);
            inp.setf(b, at, bv);
        }
    }
    let held = prog.view("held bits");
    for k in (0..inp.data[held].len()).step_by(4) {
        let w = match case.mode {
            50 => u32::MAX,
            51 => 0,
            _ => rng.next_u32() & rng.next_u32(),
        };
        inp.set(held, k, w);
    }
    let mask = prog.view("mask bits");
    for k in (0..inp.data[mask].len()).step_by(4) {
        let w = if rng.below(6) == 0 { 1 << rng.below(32) } else { 0 };
        inp.set(mask, k, w);
    }
}

/// The console's tile words (doc of [`c0c028454b58543f0`]); a pixel is flagged where the
/// translation's output is B and B is not A. The console takes the waves' bits and maxima in
/// any order, so a replacement may do so too: the word is the same.
fn model_0c028454(prog: &Program, case: &Case, inp: &Inputs, out: &Outputs) -> Vec<Expect> {
    if (100..100 + FMADS).contains(&case.mode) {
        report_probe(prog, case, inp, out);
    }
    if case.mode >= SWEEP_MODE {
        report_sweep(prog, case, inp, out);
    }
    let (a, b, s) = (prog.view("A"), prog.view("B"), prog.view("out"));
    let tiles = prog.view("tile words");
    let mask = prog.view("mask bits");
    let enable = inp.dword(prog.view("switch"), 228) & 1 != 0;
    let unmasked = inp.dword(prog.view("s raw"), 1324) == 0x3f80_0000;
    let pitch = inp.float(prog.view("p raw"), 68) as u32;
    let c = prog.view("c");
    let (cy, cz) = (inp.dword(c, 4), inp.dword(c, 8));
    let elements = inp.data[tiles].len() / 4;
    let mut expect = Vec::new();
    for gy in 0..case.groups[1] {
        for gx in 0..case.groups[0] {
            let mut bits = 0u32;
            let mut most = 0.0f32;
            for i in 0..256u32 {
                let (x, y) = (gx * 16 + (i & 15), gy * 16 + (i >> 4));
                if x >= W || y >= H {
                    continue;
                }
                let at = ((y * W + x) * 4) as usize;
                let (ab, bb, sb) = (inp.dword(a, at), inp.dword(b, at), out.dword(s, at));
                let flagged = sb == bb && bb != ab;
                let p = pitch.wrapping_mul(y).wrapping_add(x);
                let word_at = ((p >> 5) * 4) as usize;
                let masked = !unmasked
                    && word_at + 4 <= inp.data[mask].len()
                    && (inp.dword(mask, word_at) >> (p & 31)) & 1 != 0;
                bits |= u32::from(flagged) << 1 | u32::from(masked);
                if flagged && enable {
                    most = most.max(f32::from_bits(bb));
                }
            }
            let low = if most > 0.0 { ((65535.0 * most).ceil() as u32) & 0xffff } else { 0 };
            let element = cz.wrapping_mul(gy).wrapping_add(gx).wrapping_add(cy << 1).min(134_217_727) as usize;
            if element < elements {
                let value = bits << 16 | low;
                // LARP_MODEL_DEBUG: the pixels the model takes as flagged, where the translation's
                // word is not the model's.
                if std::env::var_os("LARP_MODEL_DEBUG").is_some() && out.dword(tiles, element * 4) != value {
                    for i in 0..256u32 {
                        let (x, y) = (gx * 16 + (i & 15), gy * 16 + (i >> 4));
                        let at = ((y * W + x) * 4) as usize;
                        let (ab, bb, sb) = (inp.dword(a, at), inp.dword(b, at), out.dword(s, at));
                        if sb == bb && bb != ab {
                            eprintln!(
                                "      model debug: tile ({gx}, {gy}) pixel ({x}, {y}): A {ab:#010x} ({:e}) B {bb:#010x} ({:e}) out {sb:#010x}",
                                f32::from_bits(ab),
                                f32::from_bits(bb)
                            );
                        }
                    }
                }
                expect.push(Expect { view: tiles, dword: element, value });
            }
        }
    }
    expect
}

// ---------------------------------------------------------------------------------------------
// 0c028454: a CPU model of the float code (.ll 561-985), each FMad fused or not, for the probes.
//
// The translation's FMads carry no `dx.precise` and the replacement's do (a `precise` `mad`), so a
// driver could fuse the one and not the other. A probe case sets constants so that one FMad's
// rounding alone decides, at every pixel, whether the pixel takes A or B (whether the others are
// fused or not); the harness then compares the two programs there, and the model says which
// rounding the translation took.

/// The FMads of the float code in the translation's order (bit n of a mask: FMad n fused).
const FMADS: u32 = 31;
const FUSED: u64 = (1 << FMADS) - 1;
const UNFUSED: u64 = 0;
const OP_FINAL: u32 = 29;
const OP_DITHER: u32 = 30;
const FMAD_NAMES: [&str; FMADS as usize] = [
    "v494, .ll 614",
    "v497, .ll 617",
    "v503, .ll 623",
    "v507, .ll 627",
    "v510, .ll 630",
    "v516, .ll 636",
    "v538, .ll 658",
    "v560, .ll 680",
    "v568, .ll 688",
    "v570, .ll 690",
    "v572, .ll 692",
    "v592, .ll 712",
    "v594, .ll 714",
    "v596, .ll 716",
    "v598, .ll 718",
    "v600, .ll 720",
    "v602, .ll 722",
    "bound 0 e1, .ll 726",
    "bound 0 e2, .ll 729",
    "bound 0 e3, .ll 740",
    "bound 1 e1, .ll 766",
    "bound 1 e2, .ll 769",
    "bound 1 e3, .ll 780",
    "bound 2 e1, .ll 806",
    "bound 2 e2, .ll 809",
    "bound 2 e3, .ll 820",
    "bound 3 e1, .ll 846",
    "bound 3 e2, .ll 849",
    "bound 3 e3, .ll 860",
    "v779 the final scale, .ll 917",
    "v813 the dither, .ll 953",
];

/// 0x41855556, the final scale.
fn scale() -> f32 {
    f32::from_bits(0x4185_5556)
}

/// a * b + c rounded once: the product exact in f64, the sum rounded to odd, then to f32 (one
/// correct rounding).
fn fma32(a: f32, b: f32, c: f32) -> f32 {
    let p = f64::from(a) * f64::from(b);
    let c = f64::from(c);
    let s = p + c;
    if !s.is_finite() || s == 0.0 {
        return s as f32;
    }
    let z = s - p;
    let e = (p - (s - z)) + (c - z);
    let mut bits = s.to_bits();
    if e != 0.0 && bits & 1 == 0 {
        if (e > 0.0) == (s > 0.0) {
            bits += 1;
        } else {
            bits -= 1;
        }
    }
    f64::from_bits(bits) as f32
}

fn fmad(mask: u64, op: u32, a: f32, b: f32, c: f32) -> f32 {
    if mask >> op & 1 != 0 { fma32(a, b, c) } else { a * b + c }
}

/// The console's legacy multiply: 0 when either is 0.
fn legacy(a: f32, b: f32) -> f32 {
    if a == 0.0 || b == 0.0 { 0.0 } else { a * b }
}

fn max_z(a: f32, b: f32) -> f32 {
    if (a.to_bits() | b.to_bits()) & 0x7fff_ffff == 0 {
        f32::from_bits(a.to_bits() & b.to_bits())
    } else {
        a.max(b)
    }
}

fn min_z(a: f32, b: f32) -> f32 {
    if (a.to_bits() | b.to_bits()) & 0x7fff_ffff == 0 {
        f32::from_bits(a.to_bits() | b.to_bits())
    } else {
        a.min(b)
    }
}

fn saturate(x: f32) -> f32 {
    if x.is_nan() { 0.0 } else { x.max(0.0).min(1.0) }
}

/// The views the model reads.
struct Ix {
    a: usize,
    b: usize,
    held: usize,
    switch: usize,
    p: usize,
    q: usize,
    r: usize,
    s: usize,
    out: usize,
}

impl Ix {
    fn new(prog: &Program) -> Ix {
        Ix {
            a: prog.view("A"),
            b: prog.view("B"),
            held: prog.view("held bits"),
            switch: prog.view("switch"),
            p: prog.view("p raw"),
            q: prog.view("q"),
            r: prog.view("r"),
            s: prog.view("s raw"),
            out: prog.view("out"),
        }
    }
}

struct Floats {
    v598: f32,
    v600: f32,
    v602: f32,
    v782: f32,
}

/// The float code of a pixel (.ll 561-922) with B `b`.
fn float_code(ix: &Ix, inp: &Inputs, px: u32, py: u32, b: f32, mask: u64) -> Floats {
    let p = |byte: usize| inp.float(ix.p, byte);
    let q = |byte: usize| inp.float(ix.q, byte);
    let r = |byte: usize| inp.float(ix.r, byte);
    let m = |op: u32, a: f32, b: f32, c: f32| fmad(mask, op, a, b, c);
    let fy2 = py as f32 * 2.0;
    let fx2 = px as f32 * 2.0;
    let d1 = p(12) + 1.0;
    let v494 = m(0, -fy2, p(80), 1.0);
    let v495 = d1 - b;
    let v497 = m(1, fx2, p(76), -1.0);
    let v503 = m(2, p(20), v494, p(24));
    let v504 = 1.0 / v495;
    let v507 = m(3, p(32), v494, p(36));
    let v510 = m(4, v494, p(44), p(48));
    let v516 = m(5, p(16), v497, v503);
    let v538 = m(6, p(28), v497, v507);
    let v560 = m(7, p(40), v497, v510);
    let v566 = legacy(p(8), v504);
    let v568 = m(8, v566, v516, r(176));
    let v570 = m(9, v566, v538, r(180));
    let v572 = m(10, v566, v560, r(184));
    let (v579, v584, v589) = (legacy(q(0), v568), legacy(q(4), v568), legacy(q(8), v568));
    let v592 = m(11, q(16), v570, v579);
    let v594 = m(12, q(20), v570, v584);
    let v596 = m(13, q(24), v570, v589);
    let v598 = m(14, q(32), v572, v592);
    let v600 = m(15, q(36), v572, v594);
    let v602 = m(16, q(40), v572, v596);
    let more = inp.dword(ix.q, 452) != 0;
    let bound = |k: usize| -> f32 {
        let (a, c, op) = (144 + 16 * k, 208 + 16 * k, 17 + 3 * k as u32);
        let e1 = m(op, q(a), v598, q(c));
        let e2 = m(op + 1, q(a + 4), v600, q(c + 4));
        let mm = e1.abs().max(e2.abs());
        if !more {
            return mm;
        }
        let e3 = m(op + 2, q(a + 8), v602, q(c + 8) + -0.5);
        let f = f32::from_bits(0xbecc_cccd) + e3.abs();
        let g = if f.to_bits() & 0x7fff_ffff == 0 { 0.0 } else { 0.0f32.max(f) };
        let h = if g == 0.0 { 0.0 } else { f32::from_bits(0x40a0_0001) * g };
        max_z(h, mm)
    };
    let v782 = if inp.dword(ix.q, 136) != 0 {
        let v764 = min_z(min_z(bound(0), bound(1)), bound(2));
        let v767 = 1.0f32.min(v764);
        let v776 = min_z(v767, bound(3));
        let v778 = if q(140) as i32 == 3 { v767 } else { v776 };
        saturate(m(OP_FINAL, v778, scale(), -6.0))
    } else {
        1.0
    };
    Floats { v598, v600, v602, v782 }
}

/// The dither's threshold at a pixel (.ll 923-981).
fn threshold(ix: &Ix, inp: &Inputs, px: u32, py: u32, mask: u64) -> f32 {
    let third = f32::from_bits(0x3eaa_aaab);
    let v794 = third * inp.dword(ix.s, 1532).wrapping_add(px) as f32;
    let v795 = third * inp.dword(ix.s, 1536).wrapping_add(py) as f32;
    let below_one = |x: f32| {
        let f = x - x.floor();
        if f >= 1.0 { f32::from_bits(0x3f7f_ffff) } else { f }
    };
    let v798 = below_one(v794);
    let v802 = if v794 >= -v794 { v798 } else { -v798 };
    let v805 = below_one(v795);
    let v810 = if v802 == 0.0 { 0.0 } else { 3.0 * v802 };
    let v812 = if v795 >= -v795 { v805 } else { -v805 };
    let v813 = fmad(mask, OP_DITHER, 9.0, v812, v810);
    let u823 = inp.dword(ix.s, 1520).wrapping_add(v813 as i32 as u32) % 9;
    if u823 == 0 {
        return f32::from_bits(0x3f66_6666);
    }
    let f835 = ((0x1847_6352u32 >> (((u823 << 2) + 28) & 28)) & 15) as f32;
    if f835 == 0.0 { 0.0 } else { f32::from_bits(0x3dcc_cccd) * f835 }
}

/// Whether the pixel takes A (`Some(true)`) or B through the float code; `None` where it does
/// not reach it (switch off, not B != 0 and B > A, its held bit set).
fn takes_a(ix: &Ix, inp: &Inputs, px: u32, py: u32, mask: u64) -> Option<bool> {
    if inp.dword(ix.switch, 228) & 1 == 0 {
        return None;
    }
    let at = ((py * W + px) * 4) as usize;
    let (a, b) = (inp.float(ix.a, at), inp.float(ix.b, at));
    if !(b != 0.0 && b > a) {
        return None;
    }
    let (hx, hy) =
        (inp.dword(ix.s, 900).wrapping_sub(1).min(px), inp.dword(ix.s, 904).wrapping_sub(1).min(py >> 4));
    let held = if hx < W && hy < H / 16 { inp.dword(ix.held, ((hy * W + hx) * 4) as usize) } else { 0 };
    if held >> (py & 15) & 1 != 0 {
        return None;
    }
    Some(float_code(ix, inp, px, py, b, mask).v782 < threshold(ix, inp, px, py, mask))
}

/// Whether FMad `op` alone decides the pixel: fused it gives one side and not fused the other,
/// with the others all fused and all not.
fn decided_by(ix: &Ix, inp: &Inputs, px: u32, py: u32, op: u32) -> bool {
    let s = |mask: u64| takes_a(ix, inp, px, py, mask);
    let fused = s(FUSED);
    fused.is_some() && fused == s(UNFUSED ^ 1 << op) && fused != s(FUSED ^ 1 << op) && fused != s(UNFUSED)
}

fn ulps(x: f32, n: i32) -> f32 {
    f32::from_bits(x.to_bits().wrapping_add_signed(n))
}

/// The probe of FMad `op`: every pixel takes the float code with A 0.5 and B 1 (so 1 / (d1 - B)
/// is exact), the held bits clear, the dither's threshold 0.5 everywhere (offsets so large the
/// dither is 0, index 2), one bound active and the others 1; random constants, then the active
/// bound's addend scanned until FMad `op`'s rounding decides a target pixel.
fn probe_0c028454(prog: &Program, case: &Case, inp: &mut Inputs, op: u32) {
    let ix = Ix::new(prog);
    let mut rng = Rng::new(case.seed ^ 0x0c02_8454_9a0b_e000);
    for k in (0..inp.data[ix.a].len()).step_by(4) {
        inp.setf(ix.a, k, 0.5);
        inp.setf(ix.b, k, 1.0);
    }
    for k in (0..inp.data[ix.held].len()).step_by(4) {
        inp.set(ix.held, k, 0);
    }
    inp.set(ix.switch, 228, 1);
    inp.set(ix.s, 900, W);
    inp.set(ix.s, 904, H / 16);
    inp.set(ix.s, 1532, 0x7000_0000);
    inp.set(ix.s, 1536, 0x7000_0000);
    inp.set(ix.s, 1520, 2);
    inp.set(ix.q, 136, 1);
    let target = 6.5f32 / scale();
    let signed = |rng: &mut Rng, lo: f32, hi: f32| {
        let m = rng.range(lo, hi);
        if rng.below(2) == 0 { m } else { -m }
    };
    // The bound that decides, and which of its terms (0 e1, 1 e2, 2 e3).
    let (active, term) = match op {
        12 | 15 => (0, 1),
        13 | 16 => (0, 2),
        17..=28 => (((op - 17) / 3) as usize, (op - 17) % 3),
        _ => (0, 0),
    };
    let mut found: Option<(u32, String)> = None;
    let mut best: Option<(u32, usize, (f32, u32, u32, u32))> = None;
    for attempt in 0..600u32 {
        for byte in [8, 16, 20, 24, 28, 32, 36, 40, 44, 48] {
            inp.setf(ix.p, byte, signed(&mut rng, 0.25, 2.0));
        }
        inp.setf(ix.p, 12, 1.0);
        for byte in [76, 80] {
            inp.setf(ix.p, byte, signed(&mut rng, 0.005, 0.03));
        }
        for byte in [0, 4, 8, 16, 20, 24, 32, 36, 40] {
            inp.setf(ix.q, byte, signed(&mut rng, 0.25, 2.0));
        }
        for byte in [176, 180, 184] {
            inp.setf(ix.r, byte, signed(&mut rng, 0.25, 2.0));
        }
        for k in 0..4usize {
            let (mut av, mut cv) = ([0.0f32; 3], [1.0f32, 0.0, 0.5]);
            if k == active {
                cv = [0.0, 0.0, if term == 2 { 0.0 } else { 0.5 }];
                av[term as usize] = signed(&mut rng, 0.25, 2.0);
            }
            for i in 0..3 {
                inp.setf(ix.q, 144 + 16 * k + 4 * i, av[i]);
                inp.setf(ix.q, 208 + 16 * k + 4 * i, cv[i]);
            }
        }
        inp.set(ix.q, 452, u32::from(term == 2));
        inp.setf(ix.q, 140, if active == 3 { 0.0 } else { 3.0 });
        if op == OP_FINAL {
            // Bound 0's factor 0, so every pixel's bound is its addend (exact); per threshold (the
            // dither's index), the addend scanned in ulps around (6 + t) / K: the final FMad's
            // rounding decides where K * v778 and its rounding lie either side of 6 + t.
            inp.setf(ix.q, 144, 0.0);
            let index = attempt % 9;
            inp.set(ix.s, 1520, index);
            let t = threshold(&ix, inp, 0, 0, FUSED);
            let start = (6.0 + t) / scale();
            let hit = (0..512).map(|i| if i % 2 == 0 { i / 2 } else { -(i / 2) - 1 }).find(|&n| {
                inp.setf(ix.q, 208, ulps(start, n));
                decided_by(&ix, inp, 0, 0, op)
            });
            if let Some(n) = hit {
                inp.setf(ix.q, 208, ulps(start, n));
                found = Some((
                    attempt,
                    format!("threshold {t} (index {index}), bound {:#010x}", ulps(start, n).to_bits()),
                ));
                break;
            }
            if attempt >= 17 {
                break;
            }
            continue;
        }
        if op == OP_DITHER {
            // The bound fixed between two thresholds (the same either rounding of the final
            // scale); small offsets, so the dither has bits to round: the pixels where its
            // rounding moves the threshold across the bound.
            inp.setf(ix.q, 144, 0.0);
            let level = [0.15f32, 0.25, 0.35, 0.45, 0.55, 0.65, 0.75, 0.85][rng.below(8) as usize];
            let (bx, by) = (1 + rng.below(23), 1 + rng.below(23));
            let (ox, oy) = (rng.below(1 << bx), rng.below(1 << by));
            let index = rng.below(9);
            let set = |inp: &mut Inputs| {
                inp.setf(ix.q, 208, (level + 6.0) / scale());
                inp.set(ix.s, 1532, ox);
                inp.set(ix.s, 1536, oy);
                inp.set(ix.s, 1520, index);
            };
            set(inp);
            let (vf, vu) =
                (float_code(&ix, inp, 0, 0, 1.0, FUSED).v782, float_code(&ix, inp, 0, 0, 1.0, UNFUSED).v782);
            let n = (0..W * H)
                .filter(|&i| {
                    let t = |mask: u64| threshold(&ix, inp, i % W, i / W, mask);
                    (vf < t(FUSED)) != (vf < t(FUSED ^ 1 << op))
                        && (vu < t(UNFUSED)) != (vu < t(UNFUSED ^ 1 << op))
                })
                .count();
            if n > best.as_ref().map_or(0, |(_, n, _)| *n) {
                best = Some((attempt, n, (level, ox, oy, index)));
            }
            if attempt >= 200 {
                break;
            }
            continue;
        }
        let (tx, ty) = (rng.below(W), rng.below(H));
        let f = float_code(&ix, inp, tx, ty, 1.0, FUSED);
        let (abyte, cbyte) = (144 + 16 * active + 4 * term as usize, 208 + 16 * active + 4 * term as usize);
        let factor = inp.float(ix.q, abyte);
        let start = match term {
            0 => target - factor * f.v598,
            1 => target - factor * f.v600,
            _ => 0.4 + target / f32::from_bits(0x40a0_0001) + 0.5 - factor * f.v602,
        };
        if !start.is_finite() || start.abs() < 1.0e-6 {
            continue;
        }
        let hit = (0..256).map(|i| if i % 2 == 0 { i / 2 } else { -(i / 2) - 1 }).find(|&n| {
            inp.setf(ix.q, cbyte, ulps(start, n));
            decided_by(&ix, inp, tx, ty, op)
        });
        if let Some(n) = hit {
            inp.setf(ix.q, cbyte, ulps(start, n));
            found = Some((attempt, format!("target pixel {tx} {ty}")));
            break;
        }
    }
    if let Some((attempt, _, (level, ox, oy, index))) = best {
        inp.setf(ix.q, 208, (level + 6.0) / scale());
        inp.set(ix.s, 1532, ox);
        inp.set(ix.s, 1536, oy);
        inp.set(ix.s, 1520, index);
        found = Some((attempt, format!("offsets {ox} {oy}, index {index}")));
    }
    match found {
        Some((attempt, what)) => {
            let n = (0..W * H).filter(|&i| decided_by(&ix, inp, i % W, i / W, op)).count();
            eprintln!(
                "  probe FMad {op} ({}): constants found at try {attempt} ({what}); it alone decides {n} of {} pixels",
                FMAD_NAMES[op as usize],
                W * H
            );
        }
        None => eprintln!(
            "  probe FMad {op} ({}): no constants found; the case runs the last tried",
            FMAD_NAMES[op as usize]
        ),
    }
}

/// For a probe case: which rounding the translation took (its output A or B against the model,
/// all FMads fused or none, and at the pixels the probed FMad alone decides).
fn report_probe(prog: &Program, case: &Case, inp: &Inputs, out: &Outputs) {
    let op = case.mode - 100;
    let ix = Ix::new(prog);
    let (mut reached, mut fused, mut unfused, mut decided, mut took_fused, mut took_unfused) = (0, 0, 0, 0, 0, 0);
    for py in 0..H {
        for px in 0..W {
            let Some(f) = takes_a(&ix, inp, px, py, FUSED) else { continue };
            let u = takes_a(&ix, inp, px, py, UNFUSED).expect("reached");
            let at = ((py * W + px) * 4) as usize;
            let took_a = out.dword(ix.out, at) == inp.dword(ix.a, at);
            reached += 1;
            fused += usize::from(took_a == f);
            unfused += usize::from(took_a == u);
            if decided_by(&ix, inp, px, py, op) {
                decided += 1;
                took_fused += usize::from(took_a == f);
                took_unfused += usize::from(took_a == u);
            }
        }
    }
    eprintln!(
        "  {}: {reached} pixels reach the float code; the translation is the all-fused model at {fused}, the unfused at {unfused}; \
         at the {decided} pixels FMad {op} alone decides it took the fused side at {took_fused}, the unfused at {took_unfused}",
        case.name
    );
}

/// The boundary sweeps: modes `SWEEP_MODE + n` for n below `SWEEPS`.
const SWEEP_MODE: u32 = 300;
const SWEEPS: u32 = 16;

/// A float's place in the order of the floats (+0 and -0 the same), and back.
fn order_key(x: f32) -> i64 {
    let b = x.to_bits();
    if b >> 31 != 0 { -i64::from(b & 0x7fff_ffff) } else { i64::from(b) }
}

fn from_key(k: i64) -> f32 {
    if k < 0 { f32::from_bits((-k) as u32 | 0x8000_0000) } else { f32::from_bits(k as u32) }
}

/// Sweep `n`: every pixel reaches the float code (A -4, held bits clear, the switch and the
/// dither path on, small dither offsets as the game has them); one bound (n / 3 % 4) and one of its
/// terms (n % 3) active, the others 1, as in the probes; random constants, the active term's
/// addend set so that it is 0 near a random B at the middle pixel. Then each pixel's B is put
/// within 4 ulps of a B where the CPU model (all FMads fused, the reciprocal correctly rounded)
/// turns from A to B: 1 / (d1 - B) is not exact there (unlike the probes), and every op of the
/// float code, not only the FMads, can decide pixels. Where the model has no turn, B is random.
fn sweep_0c028454(prog: &Program, case: &Case, inp: &mut Inputs, n: u32) {
    let ix = Ix::new(prog);
    let mut rng = Rng::new(case.seed ^ 0x0c02_8454_5eee_0000);
    for k in (0..inp.data[ix.a].len()).step_by(4) {
        inp.setf(ix.a, k, -4.0);
    }
    for k in (0..inp.data[ix.held].len()).step_by(4) {
        inp.set(ix.held, k, 0);
    }
    inp.set(ix.switch, 228, 1);
    inp.set(ix.s, 900, W);
    inp.set(ix.s, 904, H / 16);
    inp.set(ix.s, 1532, rng.below(1 << 12));
    inp.set(ix.s, 1536, rng.below(1 << 12));
    inp.set(ix.s, 1520, rng.below(9));
    inp.set(ix.q, 136, 1);
    let signed = |rng: &mut Rng, lo: f32, hi: f32| {
        let m = rng.range(lo, hi);
        if rng.below(2) == 0 { m } else { -m }
    };
    for byte in [8, 16, 20, 24, 28, 32, 36, 40, 44, 48] {
        inp.setf(ix.p, byte, signed(&mut rng, 0.25, 2.0));
    }
    inp.setf(ix.p, 12, 1.0);
    for byte in [76, 80] {
        inp.setf(ix.p, byte, signed(&mut rng, 0.0005, 0.005));
    }
    for byte in [0, 4, 8, 16, 20, 24, 32, 36, 40] {
        inp.setf(ix.q, byte, signed(&mut rng, 0.25, 2.0));
    }
    for byte in [176, 180, 184] {
        inp.setf(ix.r, byte, signed(&mut rng, 0.25, 2.0));
    }
    let (active, term) = (((n / 3) % 4) as usize, (n % 3) as usize);
    for k in 0..4usize {
        let (mut av, mut cv) = ([0.0f32; 3], [1.0f32, 0.0, 0.5]);
        if k == active {
            cv = [0.0, 0.0, if term == 2 { 0.0 } else { 0.5 }];
            av[term] = signed(&mut rng, 0.25, 2.0);
        }
        for i in 0..3 {
            inp.setf(ix.q, 144 + 16 * k + 4 * i, av[i]);
            inp.setf(ix.q, 208 + 16 * k + 4 * i, cv[i]);
        }
    }
    inp.set(ix.q, 452, u32::from(term == 2 || rng.below(2) == 0));
    inp.setf(ix.q, 140, if active == 3 { 0.0 } else { 3.0 });
    // The active term's addend: its product's negative at the middle pixel and a random B.
    let mid = rng.range(-3.0, 1.75);
    let f = float_code(&ix, inp, W / 2, H / 2, mid, FUSED);
    let (abyte, cbyte) = (144 + 16 * active + 4 * term, 208 + 16 * active + 4 * term);
    let factor = inp.float(ix.q, abyte);
    let v = [f.v598, f.v600, f.v602][term];
    let addend = if term == 2 { 0.5 - factor * v } else { -(factor * v) };
    if addend.is_finite() {
        inp.setf(ix.q, cbyte, addend);
    }
    let (lo, hi) = (-3.75f32, 2.0f32 - 1.0 / 64.0);
    let samples: Vec<i64> = (0..=64).map(|j| order_key(lo + (hi - lo) * j as f32 / 64.0)).collect();
    let mut placed = 0;
    for py in 0..H {
        for px in 0..W {
            let seen: &Inputs = inp;
            let t = threshold(&ix, seen, px, py, FUSED);
            let takes = |k: i64| float_code(&ix, seen, px, py, from_key(k), FUSED).v782 < t;
            let turn = samples.windows(2).find(|w| takes(w[0]) != takes(w[1])).map(|w| {
                let (mut a, mut b) = (w[0], w[1]);
                let side = takes(a);
                while b - a > 1 {
                    let m = a + (b - a) / 2;
                    if takes(m) == side {
                        a = m;
                    } else {
                        b = m;
                    }
                }
                b
            });
            let at = ((py * W + px) * 4) as usize;
            let value = match turn {
                Some(k) if from_key(k).abs() > 1.0e-30 => {
                    placed += 1;
                    from_key(k + i64::from(rng.below(8)) - 4)
                }
                _ => rng.range(lo, hi),
            };
            inp.setf(ix.b, at, if value == 0.0 { 0.5 } else { value });
        }
    }
    eprintln!(
        "  sweep {n} (bound {active}, term {term}): {placed} of {} pixels within 4 ulps of B of a turn of the model",
        W * H
    );
}

/// For a sweep: how often the translation's choice is the CPU model's (all FMads fused; the
/// harness compares the two programs at every pixel in any case).
fn report_sweep(prog: &Program, case: &Case, inp: &Inputs, out: &Outputs) {
    let ix = Ix::new(prog);
    let (mut reached, mut fused, mut unfused) = (0, 0, 0);
    for py in 0..H {
        for px in 0..W {
            let Some(f) = takes_a(&ix, inp, px, py, FUSED) else { continue };
            let u = takes_a(&ix, inp, px, py, UNFUSED).expect("reached");
            let at = ((py * W + px) * 4) as usize;
            let took_a = out.dword(ix.out, at) == inp.dword(ix.a, at);
            reached += 1;
            fused += usize::from(took_a == f);
            unfused += usize::from(took_a == u);
        }
    }
    eprintln!(
        "  {}: {reached} pixels reach the float code; the translation is the all-fused model at {fused}, the unfused at {unfused}",
        case.name
    );
}

// ---------------------------------------------------------------------------------------------
// fd46520032208bed: per 64 x 64 block, 32 weighted bins of two sampled textures into a 3D view.

const FW: u32 = 200;
const FH: u32 = 136;

/// The plan's item 2. The translation (`.ll`): numthreads 64, thread (i & 7, (i >> 3) & 7);
/// rows gy * 64 + ty + 8 k below the height (dword 63 of the constants at table 1 +0x80), columns
/// gx * 64 + tx + 8 k below the width (dword 62); the textures at table 1 +0x20 and +0x40
/// sampled (immediate sampler 0, level 0) at (dword 60 * (column + 0.5), dword 61 * (row +
/// 0.5)); the parameters texels (2..4, 0) of the texture at +0x00; dwords 0 and 11 switches; one
/// float of the raw view at table 0 +0x80. Bins of 16-bit weights in group memory; the 3D view
/// at table 1 +0x60 gets (gx, gy, bin) for 32 bins.
pub fn fd46520032208bed() -> Program {
    let color = |name, byte| {
        view(name, 1, byte, tex2d(DXGI_FORMAT_R32G32B32A32_FLOAT, FW, FH, false), Fill::Floats(0.0, 1.0))
    };
    let views = vec![
        view("scale", 0, 0x80, Kind::RawSrv { bytes: 64, stride: 16 }, Fill::Floats(0.25, 2.0)),
        view("params", 1, 0x00, tex2d(DXGI_FORMAT_R32G32B32A32_FLOAT, 8, 1, false), Fill::Floats(0.05, 1.0)),
        color("color 0x20", 0x20),
        color("color 0x40", 0x40),
        view(
            "bins",
            1,
            0x60,
            Kind::Tex3d { format: DXGI_FORMAT_R32G32B32A32_FLOAT, width: 8, height: 8, depth: 32, uav: true },
            Fill::Bits,
        ),
        view("constants", 1, 0x80, Kind::Constants { bytes: 256 }, Fill::Floats(-0.5, 1.5)),
    ];
    let base = |name: &str, seed: u64, groups: [u32; 2]| {
        Case::new(name, seed, [groups[0], groups[1], 1])
            .set("constants", 0, 1)
            .set("constants", 44, 1)
            .setf("constants", 240, 1.0 / FW as f32)
            .setf("constants", 244, 1.0 / FH as f32)
            .set("constants", 248, FW)
            .set("constants", 252, FH)
    };
    // The log range: parameter texel (4, 0) .y (its low end) and .z (its high end). Seeded from
    // [0.05, 1) the two are as often the wrong way round, and then every pixel takes bin 0 with
    // the same weights; a range around the luminances spreads the pixels over the bins.
    let wide = |name: &str, seed: u64, groups: [u32; 2]| {
        base(name, seed, groups).setf("params", 68, 1.0 / 1024.0).setf("params", 72, 2.0)
    };
    let mut cases = vec![
        base("200 x 136, both switches on", 41, [4, 3]),
        base("dword 0 off", 42, [4, 3]).set("constants", 0, 0),
        base("dword 11 off", 43, [4, 3]).set("constants", 44, 0),
        base("both switches off", 44, [4, 3]).set("constants", 0, 0).set("constants", 44, 0),
        base("switches other non-zero values", 45, [4, 3]).set("constants", 0, 0x8000_0000).set("constants", 44, 2),
        base("colors 0, -0, denormals and large values", 46, [4, 3]).mode(1),
        base("the same, dword 11 off", 47, [4, 3]).mode(1).set("constants", 44, 0),
        base("edge groups wholly outside 200 x 136", 48, [5, 4]),
        base("192 x 128, groups exactly over it and outside", 49, [4, 3])
            .set("constants", 248, 192)
            .set("constants", 252, 128),
        base("width 0", 50, [2, 2]).set("constants", 248, 0),
        base("constants in the heap view", 51, [4, 3]).in_heap(),
        base("raw view shifted 4", 52, [4, 3]).shift(4),
        base("raw view shifted 12, constants in the heap view", 53, [4, 3]).shift(12).in_heap(),
        // The same over a log range the luminances fall in (2^-10 .. 2).
        wide("range 2^-10 .. 2, both switches on", 61, [4, 3]),
        wide("range 2^-10 .. 2, dword 0 off", 62, [4, 3]).set("constants", 0, 0),
        wide("range 2^-10 .. 2, dword 11 off", 63, [4, 3]).set("constants", 44, 0),
        wide("range 2^-10 .. 2, both switches off", 64, [4, 3]).set("constants", 0, 0).set("constants", 44, 0),
        wide("range 2^-10 .. 2, switches 0x80000000 and 2", 65, [4, 3])
            .set("constants", 0, 0x8000_0000)
            .set("constants", 44, 2),
        wide("range 2^-10 .. 2, colors 0, -0, denormals and large values", 66, [4, 3]).mode(1),
        wide("range 2^-10 .. 2, the same, dword 0 off", 67, [4, 3]).mode(1).set("constants", 0, 0),
        wide("range 2^-10 .. 2, the same, dword 11 off", 68, [4, 3]).mode(1).set("constants", 44, 0),
        wide("range 2^-10 .. 2, colors infinite and NaN too", 69, [4, 3]).mode(2),
        wide("range 2^-10 .. 2, edge groups wholly outside 200 x 136", 70, [5, 4]),
        wide("range 2^-10 .. 2, 192 x 128, groups over it and outside", 71, [4, 3])
            .set("constants", 248, 192)
            .set("constants", 252, 128),
        wide("range 2^-10 .. 2, 1 x 1", 72, [2, 2]).set("constants", 248, 1).set("constants", 252, 1),
        wide("range 2^-10 .. 2, 65 x 9", 73, [2, 1]).set("constants", 248, 65).set("constants", 252, 9),
        wide("range 2^-10 .. 2, 511 x 450, 8 x 8 groups", 74, [8, 8])
            .set("constants", 248, 511)
            .set("constants", 252, 450),
        wide("range 2^-10 .. 2, height 0", 75, [2, 2]).set("constants", 252, 0),
        wide("range 2^-10 .. 2, constants in the heap view", 76, [4, 3]).in_heap(),
        wide("range 2^-10 .. 2, raw view shifted 8", 77, [4, 3]).shift(8),
        base("narrow range 0.2 .. 0.25", 78, [4, 3]).setf("params", 68, 0.2).setf("params", 72, 0.25),
        base("narrow range 0.2 .. 0.25, both switches off", 79, [4, 3])
            .setf("params", 68, 0.2)
            .setf("params", 72, 0.25)
            .set("constants", 0, 0)
            .set("constants", 44, 0),
        base("range 0 .. 1 (low end log2 1e-8)", 80, [4, 3]).setf("params", 68, 0.0).setf("params", 72, 1.0),
        base("range 2^-20 .. 2^20", 81, [4, 3])
            .setf("params", 68, 1.0 / 1048576.0)
            .setf("params", 72, 1048576.0),
        base("ends equal (0.3)", 82, [4, 3]).setf("params", 68, 0.3).setf("params", 72, 0.3),
        base("ends the wrong way round (0.7 .. 0.1)", 83, [4, 3]).setf("params", 68, 0.7).setf("params", 72, 0.1),
        base("low end -1 (log2 NaN)", 84, [4, 3]).setf("params", 68, -1.0).setf("params", 72, 1.0),
        base("high end -1 (log2 NaN)", 85, [4, 3]).setf("params", 68, 0.01).setf("params", 72, -1.0),
        wide("range 2^-10 .. 2, scale 0", 86, [4, 3]).set("scale", 0, 0),
        wide("range 2^-10 .. 2, scale -0", 87, [4, 3]).set("scale", 0, 0x8000_0000),
        wide("range 2^-10 .. 2, scale 1e30", 88, [4, 3]).setf("scale", 0, 1.0e30),
        wide("range 2^-10 .. 2, scale 64", 89, [4, 3]).setf("scale", 0, 64.0),
    ];
    cases.extend(random_cases_fd465200(&base));
    for n in 0..6u64 {
        cases.push(base(&format!("sensitive {n}: colour terms 1, range 2^(1/64)"), 5000 + n, [4, 3]).mode(10));
        cases.push(base(&format!("sensitive {n}: colour terms 1 +- 0.03, range 1.12"), 5100 + n, [4, 3]).mode(11));
        cases.push(
            base(&format!("sensitive {n}: terms 1 +- 0.03, blend and falloff continuous"), 5200 + n, [4, 3]).mode(12),
        );
        cases.push(base(&format!("sensitive {n}: blend weight moves the colour by half"), 5300 + n, [4, 3]).mode(13));
    }
    Program {
        hash: "fd46520032208bed",
        what: "bins of two sampled textures per 64 x 64 block",
        views,
        root_constants: Vec::new(),
        cases,
        edit: Some(edit_fd465200),
        model: None,
    }
}

/// 64 cases with the image, the groups, the log range, the switches, the scale and where the
/// views lie drawn from the seed. (The first 24 found that the B390 runs the translation's sum
/// in another order than its `.ll`: the header of the replacement.)
fn random_cases_fd465200(base: &dyn Fn(&str, u64, [u32; 2]) -> Case) -> Vec<Case> {
    (0..64u64)
        .map(|n| {
            let seed = 3000 + n;
            let mut rng = Rng::new(seed ^ 0x5eed_fd46);
            let (w, h) = (1 + rng.below(480), 1 + rng.below(480));
            let gx = (w.div_ceil(64) + rng.below(2)).min(8);
            let gy = (h.div_ceil(64) + rng.below(2)).min(8);
            let lo = rng.range(-14.0, 1.0).exp2();
            let (hi, order) = match rng.below(8) {
                0 => (lo, "ends equal"),
                1 => (lo * rng.range(0.05, 1.0), "ends the wrong way round"),
                _ => (lo * rng.range(0.05, 14.0).exp2(), "range"),
            };
            let switch = |rng: &mut Rng| match rng.below(4) {
                0 => 0,
                1 => 1,
                _ => rng.next_u32(),
            };
            let (s4, s98) = (switch(&mut rng), switch(&mut rng));
            let mut said = vec![format!(
                "{w} x {h} in {gx} x {gy} groups, {order} {lo:e} .. {hi:e}, switches {s4:#x} {s98:#x}"
            )];
            let mut case = base("", seed, [gx, gy])
                .set("constants", 248, w)
                .set("constants", 252, h)
                .setf("constants", 240, 1.0 / w as f32)
                .setf("constants", 244, 1.0 / h as f32)
                .setf("params", 68, lo)
                .setf("params", 72, hi)
                .set("constants", 0, s4)
                .set("constants", 44, s98);
            if rng.below(3) == 0 {
                let scale = rng.range(-6.0, 6.0).exp2();
                case = case.setf("scale", 0, scale);
                said.push(format!("scale {scale:e}"));
            }
            if rng.below(4) == 0 {
                case = case.mode(1 + rng.below(2));
                said.push(
                    (if case.mode == 1 { "edge colors" } else { "edge colors, infinite and NaN too" }).to_owned(),
                );
            }
            if rng.below(4) == 0 {
                case = case.in_heap();
                said.push("constants in the heap view".to_owned());
            }
            let shift = 4 * rng.below(4);
            if shift != 0 {
                case = case.shift(shift);
                said.push(format!("raw view shifted {shift}"));
            }
            case.name = format!("random {n}: {}", said.join(", "));
            case
        })
        .collect()
}

/// The byte of console scalar sN in the constants (the replacement's names; .ll 171-268).
fn fd465_byte(n: u32) -> usize {
    (match n {
        4 => 0,
        5 => 4,
        80..=83 => 16 + 4 * (n - 80),
        98 => 44,
        24..=27 => 48 + 4 * (n - 24),
        28 => 64,
        31 => 76,
        32..=39 => 80 + 4 * (n - 32),
        8..=23 => 112 + 4 * (n - 8),
        64..=71 => 176 + 4 * (n - 64),
        84..=87 => 208 + 4 * (n - 84),
        29 => 224,
        76..=79 => 240 + 4 * (n - 76),
        _ => panic!("s{n} is not a constant of fd46520032208bed"),
    }) as usize
}

/// Modes 10-13: the luminances in a narrow band with the log range around it, so that a change
/// of the last bit anywhere in a pixel's float code moves its 16-bit weights or its bin. (In the
/// other cases most luminances fall outside the range or the range is wide: a replacement with one
/// luminance FMad unfused passed all of them.) The colour terms of the parameters near 1: each
/// mad(sA, texel, sC) with sA 0 (mode 10) or within 0.01 (11, 12) and sC 1, s29 0, the row and
/// column factors the sample's coordinates; both textures' colours within 0.4 % of a level.
/// Mode 10: the terms exactly 1, the range 2^(1/64) wide; 11: terms 1 +- 0.03, the range 1.12
/// wide; 12: as 11 with the blend toward the second texture and its falloff continuous (s4, s5
/// and s98 floats in (0, 1)); 13: the blend with the terms exactly 1 and the second texture's
/// colours 1.5 times the first's, so that the blend weight (the falloff's exp2 chain) moves the
/// colour by half its size, the range 1.05 .. 1.6 times the level.
fn sensitive_fd465200(prog: &Program, case: &Case, inp: &mut Inputs) {
    let mut rng = Rng::new(case.seed ^ 0xfd46_5e45);
    let c = prog.view("constants");
    let set = |inp: &mut Inputs, n: u32, v: f32| inp.setf(c, fd465_byte(n), v);
    let exact = case.mode == 10 || case.mode == 13;
    for n in [14, 15, 16, 71, 84, 85] {
        let a = if exact { 0.0 } else { rng.range(-0.01, 0.01) };
        set(inp, n, a);
    }
    for n in [8, 9, 10, 17, 18, 19, 21, 22, 23, 32, 33, 34, 36, 37, 38, 65, 66, 67] {
        set(inp, n, 1.0);
    }
    set(inp, 29, 0.0);
    for n in [86, 87] {
        let m = rng.unit();
        set(inp, n, m);
    }
    // Row factors v282 and v293 and column factors v325 and v328 the coordinates themselves.
    for (n, v) in [
        (39, 0.0),
        (13, 1.0),
        (12, 1.0),
        (35, 0.0),
        (11, 0.0),
        (64, 0.0),
        (69, 1.0),
        (70, 1.0),
        (68, 0.0),
        (20, 0.0),
    ] {
        set(inp, n, v);
    }
    if case.mode >= 12 {
        let (s4, s5, s98) = (rng.range(0.2, 0.5), rng.range(0.3, 0.6), rng.range(0.5, 1.0));
        set(inp, 4, s4);
        set(inp, 5, s5);
        set(inp, 98, s98);
        let falloff = [
            (80, 0.5),
            (81, 0.5),
            (24, rng.range(-0.1, 0.1)),
            (25, 1.0),
            (26, 1.0),
            (27, rng.range(-0.1, 0.1)),
            (82, rng.range(1.5, 2.5)),
            (83, rng.range(1.5, 2.5)),
            (28, rng.range(0.0, 0.2)),
            (31, rng.range(0.3, 0.6)),
        ];
        for (n, v) in falloff {
            set(inp, n, v);
        }
    } else {
        inp.set(c, fd465_byte(4), 0);
        inp.set(c, fd465_byte(98), 0);
    }
    let level = rng.range(-5.0, 1.0).exp2();
    let s30 = rng.range(0.5, 2.0);
    inp.setf(prog.view("scale"), 0, s30);
    for (name, times) in [("color 0x20", 1.0), ("color 0x40", if case.mode == 13 { 1.5 } else { 1.0 })] {
        let v = prog.view(name);
        for k in (0..inp.data[v].len()).step_by(4) {
            let x = level * times / s30 * (1.0 + rng.range(-0.004, 0.004));
            inp.setf(v, k, x);
        }
    }
    let params = prog.view("params");
    let (lo, hi) = match case.mode {
        10 => (level * 0.995, level * 0.995 * (1.0f32 / 64.0).exp2()),
        13 => (level * 1.05, level * 1.6),
        _ => (level * 0.95, level * 1.06),
    };
    inp.setf(params, 68, lo);
    inp.setf(params, 72, hi);
}

/// Mode 1: a sixth of the color channels 0, -0, denormal or large; mode 2: also infinite or NaN;
/// modes 10-13 [`sensitive_fd465200`].
fn edit_fd465200(prog: &Program, case: &Case, inp: &mut Inputs) {
    if (10..=13).contains(&case.mode) {
        sensitive_fd465200(prog, case, inp);
        return;
    }
    if case.mode != 1 && case.mode != 2 {
        return;
    }
    let edges: [u32; 15] = [
        0.0f32.to_bits(),
        (-0.0f32).to_bits(),
        0x0000_0001,
        0x0001_16c2,
        0x8001_16c2,
        0x007f_ffff,
        65504.0f32.to_bits(),
        1.0e30f32.to_bits(),
        (-1.0e30f32).to_bits(),
        f32::MAX.to_bits(),
        // Mode 2 only.
        f32::INFINITY.to_bits(),
        f32::NEG_INFINITY.to_bits(),
        0x7fc0_0000,
        0xffc0_1234,
        0x7f80_0001,
    ];
    let count = if case.mode == 1 { 10 } else { edges.len() as u32 };
    let mut rng = Rng::new(case.seed ^ 0xfd46_5200);
    for name in ["color 0x20", "color 0x40"] {
        let v = prog.view(name);
        for k in (0..inp.data[v].len()).step_by(4) {
            if rng.below(6) == 0 {
                inp.set(v, k, edges[rng.below(count) as usize]);
            }
        }
    }
}
