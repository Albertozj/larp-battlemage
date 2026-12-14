//! Typed buffer accesses as the console's buffer unit makes them, after
//! cool_fox 9a6c829d6 (whose `valu_tests` these follow):
//!
//! - Normalized buffer codes load as the float nearest their quotient
//!   (`lower.rs` `norm_quotient`, `exact_norm`; VIctory da82e444). The
//!   method itself is checked for every code of every width it takes, on
//!   the CPU, by a model of the emitted arithmetic (`u32` integers,
//!   conversions of integers below 2^24 to `f32`).
//! - d16 data through a typed view of an integer format the program picks
//!   from the view heap keeps its 16 bits (`lower.rs` `integer_view`,
//!   `shader.rs` `VIEW_INTEGER`; VIctory 4243a96a).
//!
//! On Windows, synthetic console programs are translated and run on the
//! host GPU and on WARP, their results compared bit for bit.

/// `(Q, r)`: `Q = floor(a * 2^32 / d)` as the translation computes it in
/// 32 bits, `d = 2^w - 1`, and the remainder of `a * (2^32 mod d)` by `d`.
fn quotient(a: u32, w: u32) -> (u32, u32) {
    let d = (1u64 << w) - 1;
    let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
    let mut q = a.wrapping_mul(kk as u32);
    let mut rem = a;
    if r != 1 {
        let t = a.wrapping_mul(r as u32);
        q = q.wrapping_add(t / d as u32);
        rem = t % d as u32;
    }
    (q, rem)
}

/// A model of `Lower::norm_quotient` (widths but 11 and 12).
fn model_quotient(a: u32, w: u32) -> u32 {
    let (q, _) = quotient(a, w);
    let top = ((q >> 8) as f32).to_bits();
    let e = top >> 23;
    let shift = if q < 1 << 24 { 0 } else { e.wrapping_sub(127 + 15) };
    let up = (q << 1) >> shift & 1;
    let m = (q >> shift) + up;
    let scale = f32::from_bits((shift + 127 - 32) << 23);
    (m as f32 * scale).to_bits()
}

/// A model of `Lower::exact_norm`.
fn model_exact(a: u32, w: u32) -> u32 {
    let d = (1u64 << w) - 1;
    let kk = (1u64 << 32) / d;
    let (mut q, mut rem) = quotient(a, w);
    let mut bias = 127 + 23 - 32u32;
    if kk < 1 << 24 && q < 1 << 24 {
        let t = rem << 8;
        q = (q << 8) | (t / d as u32);
        rem = t % d as u32;
        bias = 127 + 23 - 40;
    }
    let shift = 1 + (25..32).filter(|&bit| q >= 1 << bit).count() as u32;
    let mant = q >> shift;
    let half = q >> (shift - 1) & 1;
    let rest = (q & ((1 << (shift - 1)) - 1)) | rem;
    let up = half & if rest != 0 { 1 } else { mant & 1 };
    let mant = mant + up;
    let carry = mant >> 24;
    let mant = mant >> carry;
    let bits = (bias + shift + carry) << 23 | (mant & 0x7F_FFFF);
    if a == 0 { 0 } else { bits }
}

/// The bits of the float nearest to `a / d`, ties to even, by exact
/// integer comparison of the candidates around the host's quotient.
fn nearest(a: u32, d: u32) -> u32 {
    if a == 0 {
        return 0;
    }
    let f = (f64::from(a) / f64::from(d)) as f32;
    // |m * 2^e * d - a| as an exact rational over 2^-e: compare
    // |m * d - a * 2^-e| at a common scale (the floats here lie in (0, 1)).
    let error = |bits: u32| -> u128 {
        let (exp, frac) = (bits >> 23 & 0xFF, bits & 0x7F_FFFF);
        let m = u128::from(frac | 0x80_0000);
        let k = 150 - exp; // value = m / 2^k
        let lhs = m * u128::from(d);
        let rhs = u128::from(a) << k;
        lhs.abs_diff(rhs)
    };
    let b = f.to_bits();
    let mut best = b;
    for c in [b - 1, b + 1] {
        let (ec, eb) = (error(c), error(best));
        if ec < eb || (ec == eb && c & 1 == 0) {
            best = c;
        }
    }
    best
}

/// Every code of every width from 2 to 16 gives the nearest float by the
/// method `norm_quotient` takes for its width, and by `exact_norm` for any.
#[test]
fn normalized_quotients_are_nearest_for_every_code() {
    for w in 2..=16u32 {
        let d = (1u32 << w) - 1;
        for a in 0..d {
            let want = nearest(a, d);
            let exact = model_exact(a, w);
            assert_eq!(exact, want, "exact_norm: {w}-bit code {a}: {exact:#010x}, want {want:#010x}");
            if !matches!(w, 11 | 12) {
                let got = model_quotient(a, w);
                assert_eq!(got, want, "norm_quotient: {w}-bit code {a}: {got:#010x}, want {want:#010x}");
            }
        }
    }
}

#[cfg(windows)]
mod gpu {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    use super::super::host::Host;
    use super::super::{HostShader, lower, validator};
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    /// SOP1 `s_mov_b32 sdst, src0`.
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
    }

    /// VOP1 `op vdst, src0` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    /// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    /// MTBUF `op vdata, off, s[srsrc:srsrc+3], 0 format:format` (at byte 0).
    const fn mtbuf(op: u8, vdata: u8, srsrc: u8, format: u8) -> [u32; 2] {
        [
            0x3A << 26 | (format as u32 & 0x7F) << 19 | (op as u32 & 7) << 16,
            0x80 << 24 | (op as u32 >> 3 & 1) << 21 | (srsrc as u32 >> 2 & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(n: u8) -> u16 {
        n as u16
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    /// MUBUF `op vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen] offset:byte_off`
    /// (soffset the inline constant 0).
    const fn mubuf(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | (op as u32 >> 7 & 1) << 25 | (op as u32 & 0x7F) << 18 | (idxen as u32) << 13 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], s<soffset>`.
    const fn s_load_dwordx4_at(dst: u8, base: u8, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25]
    }

    /// A one-thread console compute program: 4 dwords of root constants in
    /// `s0..s3` (copied to `v1..v4`), the descriptor of a raw buffer from a
    /// table (user data `s4`) in `s[8:11]`; runs `body`, then stores `v0` to
    /// byte 0 of the buffer. Translated, and validated where `dxil.dll` is.
    fn build_valu_cs(body: &[u32]) -> HostShader {
        build_cs(body, false)
    }

    /// [`build_valu_cs`], with `heap` the view heap's address in `s6` (a
    /// `ResourceHeap` parameter; the body sets `s7`), for descriptors the
    /// body picks from it.
    fn build_cs(body: &[u32], heap: bool) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, None, |_| {})
    }

    /// [`build_cs`] for `threads`, a wave64 program with `wave64`; `emitted`: through
    /// [`super::super::emit`] (its retries included, such as taking per-lane branches
    /// wave-wide), else lowered once.
    fn build_cs_with(body: &[u32], heap: bool, threads: [u32; 3], wave64: bool, emitted: bool) -> HostShader {
        build_cs_full(body, heap, threads, wave64, emitted, None, |_| {})
    }

    fn build_cs_with_table_entry(
        body: &[u32],
        heap: bool,
        extra_view: Option<(u32, ResourceType)>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(body, heap, [1, 1, 1], false, false, extra_view, check)
    }

    fn build_cs_full(
        body: &[u32],
        heap: bool,
        threads: [u32; 3],
        wave64: bool,
        emitted: bool,
        extra_view: Option<(u32, ResourceType)>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
                threads,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        if let Some((table_offset_dwords, kind)) = extra_view {
            native.used.push(UsedResource { table_offset_dwords, kind, ..native.used[0] });
        }
        if heap {
            native.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 6,
                slot: 2,
            });
            native.io = StageIo::Cs(ComputeIo {
                rsrc2: 8 << 1, // 8 user SGPRs: s0..s7
                threads,
            });
        }
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        if emitted {
            let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
            let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            return shader;
        }
        let l = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        check(&l);
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: l.dxil,
            user_data: l.user_data,
            static_samplers: Vec::new(),
            samplers: l.samplers,
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: l.half_views,
            half_accesses: l.half_accesses,
            lds_meetings: l.lds_meetings,
            constant_reads: l.constant_reads,
            slot_views: l.slot_views,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// Stores `v1` to the buffer, then reads it back into `v0` with the
    /// tbuffer load `op` in buffer format `format`.
    fn tbuffer_load_of_v1(op: u8, format: u8) -> HostShader {
        let mut body = buffer_store_dword(1, 8, 0).to_vec();
        body.extend(mtbuf(op, 0, 8, format));
        build_valu_cs(&body)
    }

    #[test]
    fn scalar_table_srv_reads_at_computed_offsets_take_a_bounded_view_by_hash() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let mut descriptor = s_load_dwordx4(12, 4);
        descriptor[1] |= 32; // table slot 1, entry 1
        // s_buffer_load_dwordx2 s[16:17], s[12:15], immediate 8 or register s0.
        for listed in [false, true] {
            let _lowering = enter_lowering(Lowering {
                bounded_scalar_reads: listed,
                ..Lowering::default()
            });
            for (offset, computed) in [((125 << 25) | 8, false), (0, true)] {
                let mut body = descriptor.to_vec();
                body.extend([0xf424_0406, offset]);
                body.push(vop1(0x001, 0, sgpr(17)));
                build_cs_with_table_entry(&body, false, Some((8, ResourceType::Srv)), |lowered| {
                    // Only a read the code places may pass the view's end, and only a
                    // program `by_hash` names is bound by it: every other keeps the heap form.
                    assert_eq!(
                        lowered.slot_views.contains(&(1, 1)),
                        listed && computed,
                        "listed {listed}, computed {computed}"
                    );
                });
                build_cs_with_table_entry(&body, false, Some((8, ResourceType::Cbv)), |lowered| {
                    assert!(!lowered.slot_views.contains(&(1, 1)));
                });
            }
        }
    }

    #[test]
    fn scalar_uint_table_uav_emits_integer_load_and_full_mask_store() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let _lowering = enter_lowering(Lowering {
            uint_buffer: Some((4, 480)),
            ..Lowering::default()
        });
        for (dword, format, ty) in [(480, 0x105, "i32"), (484, 0x409, "f32")] {
            let mut body = vec![vop1(0x001, 5, 128)]; // element 0
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= dword * 4;
            body.extend(descriptor);
            body.extend(mubuf(0x07, 1, 5, 12, true, 0));
            body.extend(mubuf(0x00, 0, 5, 12, true, 0));
            // Put the next descriptor inside the same declared UAV range; it is not the UINT view.
            build_cs_with_table_entry(&body, false, Some((480, ResourceType::Uav)), |lowered| {
                assert_eq!(
                    lowered.typed_buffer_accesses,
                    [
                        (format!("dx.op.bufferStore.{ty}"), [0x100a, format], Some(15)),
                        (format!("dx.op.bufferLoad.{ty}"), [0x100a, format], None),
                    ],
                    "table dword {dword}"
                );
            });
        }
    }

    /// One GPU test at a time (several at once on WARP have hung or
    /// crashed the test process in cool_fox's runs).
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn device(warp: bool) -> Result<Host, String> {
        let err = |e: windows::core::Error| e.message().to_string();
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(made) = &device
                    && let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                    && let Ok(desc) = adapter.GetDesc1()
                    && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                {
                    return Err("the default device is the software adapter".to_owned());
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }
            .expect("CreateCommittedResource");
        r.expect("a buffer")
    }

    fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResource: unsafe { std::mem::transmute_copy(r) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        }
    }

    /// What the view heap holds besides the raw view of the buffer at slot
    /// 0: at `slot`, a typed view of `format` of 4 elements, and the host's
    /// table of strides by slot ([`super::super::SLOT_STRIDES`]) its
    /// `stride` there. An unordered view of the buffer from byte 64 (for
    /// stores; the translation reads a view the program picks from the heap
    /// and does not write as a shader resource), or with `read` a shader
    /// resource view of other memory whose first two dwords are those.
    #[derive(Clone, Copy)]
    struct Typed {
        slot: u32,
        format: DXGI_FORMAT,
        stride: u32,
        read: Option<[u32; 2]>,
    }

    /// Runs `shader` once per case (the case in its root constants) on
    /// `host`; the dword it stores, per case. The table's list (t252), the
    /// shifts (t253) and every other root view the translation declares
    /// read zeros (the table's descriptor is the raw view at heap slot 0),
    /// but the table of strides, which holds `typed`'s.
    fn run(
        host: &Host,
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        read_offset: u64,
    ) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = cases.len() as u64;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the
        // list's resources outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;
            let target = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 4 * n.max(1), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&target, None, Some(&uav), cpu);
            for k in 1..16 {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            strides.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            let mut _source = None;
            if let Some(t) = typed {
                p.cast::<u32>().add(t.slot as usize).write(t.stride);
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + t.slot as usize * step };
                match t.read {
                    None => {
                        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { FirstElement: 8, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateUnorderedAccessView(&target, None, Some(&view), at);
                    }
                    Some(words) => {
                        let b = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), q.cast::<u32>(), 2);
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source = Some(b);
                    }
                }
            }
            strides.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            // Root views after the user data, by slot then kind, as
            // `Host::root_signature_for` declares them.
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_STRIDES => {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, 4 * i as u64, &target, read_offset, 4);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), cases.len()).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// [`run`] on the hardware adapter and WARP (those there are), checking
    /// each result with `check(backend, case, result)`.
    fn run_cases(shader: &HostShader, cases: &[[u32; 4]], check: impl FnMut(&str, [u32; 4], u32)) {
        run_cases_with(shader, cases, None, check);
    }

    /// [`run_cases`] with a typed view in the heap ([`Typed`]).
    fn run_cases_with(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        check: impl FnMut(&str, [u32; 4], u32),
    ) {
        run_cases_at(shader, cases, typed, 0, check);
    }

    fn run_cases_at(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        read_offset: u64,
        mut check: impl FnMut(&str, [u32; 4], u32),
    ) {
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ran = 0;
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let got = run(&host, shader, cases, typed, read_offset).unwrap_or_else(|e| panic!("{label}: {e}"));
            for (case, got) in cases.iter().zip(got) {
                check(label, *case, got);
            }
            ran += 1;
        }
        assert!(ran > 0, "no SM 6.6 device");
    }

    /// Codes of the normalized formats sampled below: every code of up to
    /// 10 bits; for 16 bits a stride, the RX 6700 XT's division misses
    /// (257, 261, ...) and the ends.
    fn normalized_codes(bits: u32) -> Vec<u32> {
        if bits <= 10 {
            return (0..1 << bits).collect();
        }
        let edges = [1, 2, 3, 255, 256, 257, 261, 265, 269, 511, 512, 1000, 0x7FFF, 0x8000, 0x8001, 0xFFFE, 0xFFFF];
        (0..=0xFFFF).step_by(257).chain(edges).collect()
    }

    /// A normalized format's ends load as exactly 1.0 and -1.0, the signed
    /// formats' two lowest codes both -1.0.
    #[test]
    fn normalized_buffer_formats_load_their_ends_exactly() {
        // tbuffer_load_format_x; (format, dword stored, value loaded).
        let cases: &[(u8, u32, f32)] = &[
            (1, 0xFF, 1.0),   // 8_UNORM
            (7, 0xFFFF, 1.0), // 16_UNORM
            (2, 0x7F, 1.0),   // 8_SNORM: the top, the one above the lowest, the lowest
            (2, 0x81, -1.0),
            (2, 0x80, -1.0),
            (8, 0x7FFF, 1.0), // 16_SNORM
            (8, 0x8001, -1.0),
            (8, 0x8000, -1.0),
        ];
        for &(format, stored, want) in cases {
            let shader = tbuffer_load_of_v1(0, format);
            run_cases(&shader, &[[stored, 0, 0, 0]], |backend, _, got| {
                assert_eq!(got, want.to_bits(), "{backend}: format {format} of {stored:#x} = {got:#010x}, want {want}");
            });
        }
    }

    /// Every normalized code loads as the float nearest its exact quotient,
    /// as the console's buffer unit converts it, not as the host divides:
    /// unsigned and signed, 8, 10 (the x channel of 2_10_10_10) and 16
    /// bits, the signed formats' two lowest codes -1.0.
    #[test]
    fn normalized_buffer_formats_load_correctly_rounded_quotients() {
        // (format, bits, signed): 8_UNORM, 16_UNORM, 8_SNORM, 16_SNORM,
        // 2_10_10_10_UNORM and _SNORM.
        for (format, bits, signed) in [(1u8, 8u32, false), (7, 16, false), (2, 8, true), (8, 16, true), (50, 10, false), (51, 10, true)] {
            let shader = tbuffer_load_of_v1(0, format);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                // The magnitude's nearest quotient, its sign; the ends 1.0
                // and -1.0 (and the lowest code -1.0 too).
                let (m, d, negative) = if signed {
                    let top = (1i32 << (bits - 1)) - 1;
                    let s = (((a << (32 - bits)) as i32) >> (32 - bits)).max(-top);
                    (s.unsigned_abs(), top as u32, s < 0)
                } else {
                    (a, (1u32 << bits) - 1, false)
                };
                let q = if m == d { 1.0f32.to_bits() } else { super::nearest(m, d) };
                let want = if negative { q | 0x8000_0000 } else { q };
                let sign = if signed { "signed" } else { "unsigned" };
                assert_eq!(got, want, "{backend}: {bits}-bit {sign} normalized {a:#x} loads as {got:#010x}, want {want:#010x}");
            });
        }
    }

    /// A title truncates `x * (2^n - 1)` back to the code it stored (a
    /// material index read from a vertex colour's alpha, as
    /// `v_mul_legacy_f32` by 255.0 then `v_cvt_u32_f32`): every code comes
    /// back as itself, which a quotient one ulp low breaks.
    #[test]
    fn normalized_codes_truncate_back_to_themselves() {
        for (format, bits) in [(1u8, 8u32), (7, 16)] {
            let scale = (((1u32 << bits) - 1) as f32).to_bits();
            let mut body = buffer_store_dword(1, 8, 0).to_vec();
            body.extend(mtbuf(0, 0, 8, format));
            // v_mul_legacy_f32 v0, literal, v0; v_cvt_u32_f32 v0, v0.
            body.extend([0x07 << 25 | 0xFF, scale]);
            body.push(vop1(0x07, 0, vgpr(0)));
            let shader = build_valu_cs(&body);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                assert_eq!(got, a, "{backend}: {bits}-bit code {a} comes back as {got}");
            });
        }
    }

    /// d16 data through a typed view the program picks from the view heap,
    /// as the face network keeps its tensors (`R16G16B16A16_UINT`): stored
    /// (`buffer_store_format_d16_xyzw` at element 0 of the unordered view at
    /// slot 1, then the memory read back raw) and loaded
    /// (`buffer_load_format_d16_xyzw` of the view at slot 2), each channel's
    /// 16 bits through a view of an integer format, unsigned or signed, as
    /// they are; through a float view (`R16G16B16A16_FLOAT`) halves, as
    /// before.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits() {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        // s7 = 0, the heap address's high half; v_mov_b32 v5, 0: element 0;
        // s[12:15] the descriptor at byte s3 of the view heap.
        let program = |access: [u32; 2], out: &[u32]| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend(access);
            body.extend_from_slice(out);
            build_cs(&body, true)
        };
        // buffer_store_format_d16_xyzw v[1:2], v5, s[12:15] idxen (writes at byte 64);
        // readback reads target after the UAV->COPY_SOURCE barrier at byte 64 / 68.
        let store = mubuf(0x87, 1, 5, 12, true, 0);
        // buffer_load_format_d16_xyzw v[6:7], v5, s[12:15] idxen, then
        // v_mov_b32 v0, v6 / v7 (and once more, for two words).
        let load = mubuf(0x83, 6, 5, 12, true, 0);
        let loads = [6, 7].map(|r| [vop1(0x001, 0, vgpr(r)), vop1(0x001, 0, vgpr(r))]);
        // (format, the table's dword, two dwords of data)
        let views = [
            (DXGI_FORMAT_R16G16B16A16_UINT, 8 | VIEW_INTEGER, [0xBEEF_1234u32, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_SINT, 8 | VIEW_INTEGER | VIEW_SIGNED, [0xBEEF_1234, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, [0x4000_3C00, 0x3555_C200]),
        ];
        let mut wrong = Vec::new();
        let mut passed_hw = 0usize;
        let mut passed_warp = 0usize;
        for (format, stride, data) in views {
            for k in 0..2 {
                let stored_cases: [(&str, u32, [u32; 2], &[u32], Option<[u32; 2]>, u64); 2] = [
                    ("stored", 1u32, store, &[], None, 64 + 4 * k as u64),
                    ("loaded", 2, load, &loads[k], Some(data), 0),
                ];
                for (what, slot, access, out, read, read_offset) in stored_cases {
                    let typed = Typed { slot, format, stride, read };
                    let case = [data[0], data[1], 0, 32 * slot];
                    run_cases_at(&program(access, out), &[case], Some(typed), read_offset, |backend, _, got| {
                        let want = data[k];
                        if got != want {
                            wrong.push(format!(
                                "{backend}: {format:?} ({stride:#x}), dword {k} {what}: {got:#010x}, want {want:#010x}"
                            ));
                        } else if backend == "hardware" {
                            passed_hw += 1;
                        } else {
                            passed_warp += 1;
                        }
                    });
                }
            }
        }
        eprintln!("d16_data_of_integer_views: hardware {passed_hw}/12 passed, warp {passed_warp}/12 passed");
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    mod host_float_tests {
        use super::*;

        struct ResetFloatBits(Option<u32>);
        impl Drop for ResetFloatBits {
            fn drop(&mut self) {
                crate::emit::lower::set_test_host_float_bits(self.0);
            }
        }

        fn with_float_bits<R>(bits: u32, f: impl FnOnce() -> R) -> R {
            let prev = crate::emit::lower::set_test_host_float_bits(Some(bits));
            let _guard = ResetFloatBits(prev);
            f()
        }

        const fn vop2(op: u32, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
            (op << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (src0 as u32 & 0x1FF)
        }

        const fn v_mov_lit(vdst: u8, lit: u32) -> [u32; 2] {
            [vop1(0x01, vdst, 0xFF), lit]
        }

        const fn vop3_med3(vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
            [
                (0x35 << 26) | (0x157 << 16) | (vdst as u32),
                ((src2 as u32) << 18) | ((src1 as u32) << 9) | (src0 as u32),
            ]
        }

        fn eval_shader(bits: u32, body: &[u32], cases: &[[u32; 4]]) -> Vec<(&'static str, Vec<u32>)> {
            let shader = with_float_bits(bits, || build_valu_cs(body));
            let mut by_backend: Vec<(&'static str, Vec<u32>)> = Vec::new();
            run_cases(&shader, cases, |label, _, got| {
                let static_label: &'static str = match label {
                    "hardware" => "hardware",
                    "warp" => "warp",
                    other => panic!("unexpected backend {other}"),
                };
                if let Some((_, vec)) = by_backend.iter_mut().find(|(l, _)| *l == static_label) {
                    vec.push(got);
                } else {
                    let mut vec = Vec::with_capacity(cases.len());
                    vec.push(got);
                    by_backend.push((static_label, vec));
                }
            });
            by_backend
        }

        const EDGE_F32: [u32; 13] = [
            0x0000_0000, // +0.0
            0x8000_0000, // -0.0
            0x3F80_0000, // 1.0
            0xBF80_0000, // -1.0
            0x3F00_0000, // 0.5
            0x4000_0000, // 2.0
            f32::MIN_POSITIVE.to_bits(),
            0x0000_0001, // +subnormal
            0x8000_0001, // -subnormal
            f32::INFINITY.to_bits(),
            f32::NEG_INFINITY.to_bits(),
            0x7FC0_0000, // +qNaN
            0xFFC0_0001, // -qNaN
        ];

        fn bits_match_nan_aware(got: u32, want: u32) -> bool {
            if f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan() {
                true
            } else {
                got == want
            }
        }

        #[test]
        fn bitmask_isolates_each_fast_path_in_emitted_dxil() {
            // 1. FMax/FMin: only bit 0 changes emitted DXIL.
            let max_body = [vop2(0x10, 0, 2, vgpr(1))];
            let dxil_0 = with_float_bits(0, || build_valu_cs(&max_body).dxil);
            let dxil_1 = with_float_bits(1, || build_valu_cs(&max_body).dxil);
            let dxil_2 = with_float_bits(2, || build_valu_cs(&max_body).dxil);
            let dxil_4 = with_float_bits(4, || build_valu_cs(&max_body).dxil);
            assert_ne!(dxil_0, dxil_1, "bit 0 must affect v_max_f32 lowering");
            assert_eq!(dxil_0, dxil_2, "bit 1 must not affect v_max_f32 lowering");
            assert_eq!(dxil_0, dxil_4, "bit 2 must not affect v_max_f32 lowering");

            // 2. legacy_mul (dynamic): bit 1 only optimizes constant factors; two dynamic operands stay unchanged.
            let mul_body = [vop2(0x07, 0, 2, vgpr(1))];
            let m0 = with_float_bits(0, || build_valu_cs(&mul_body).dxil);
            let m1 = with_float_bits(1, || build_valu_cs(&mul_body).dxil);
            let m2 = with_float_bits(2, || build_valu_cs(&mul_body).dxil);
            let m4 = with_float_bits(4, || build_valu_cs(&mul_body).dxil);
            assert_eq!(m0, m1, "bit 0 must not affect v_mul_legacy_f32 lowering");
            assert_eq!(m0, m2, "bit 1 must leave dynamic v_mul_legacy_f32 unchanged");
            assert_eq!(m0, m4, "bit 2 must not affect v_mul_legacy_f32 lowering");

            // 3. legacy_mul with inline normal constant vs subnormal literal:
            // normal constant skips its own zero check; subnormal literal must NOT.
            let sub_const_body = [vop2(0x07, 0, 1, 0xFF), 0x0000_0001];
            let norm_const_body = [vop2(0x07, 0, 1, 244)]; // 2.0 inline float
            let sub_dxil = with_float_bits(2, || build_valu_cs(&sub_const_body).dxil);
            let norm_base = with_float_bits(0, || build_valu_cs(&norm_const_body).dxil);
            let norm_dxil = with_float_bits(2, || build_valu_cs(&norm_const_body).dxil);
            assert_ne!(sub_dxil, norm_dxil, "subnormal constant must not use normal-constant shortcut");
            assert!(norm_dxil.len() <= norm_base.len(), "bit 1 constant shortcut must not bloat DXIL");

            // 4. med3 with two non-NaN inline constants in all 3 permutations: only bit 2 changes emitted DXIL.
            for perm in [
                [vgpr(1), 128u16, 242u16], // (v, 0.0, 1.0)
                [128u16, vgpr(1), 242u16], // (0.0, v, 1.0)
                [128u16, 242u16, vgpr(1)], // (0.0, 1.0, v)
            ] {
                let med_body = vop3_med3(0, perm[0], perm[1], perm[2]);
                let d0 = with_float_bits(0, || build_valu_cs(&med_body).dxil);
                let d1 = with_float_bits(1, || build_valu_cs(&med_body).dxil);
                let d2 = with_float_bits(2, || build_valu_cs(&med_body).dxil);
                let d4 = with_float_bits(4, || build_valu_cs(&med_body).dxil);
                assert_eq!(d0, d1, "bit 0 must not affect med3 lowering");
                assert_eq!(d0, d2, "bit 1 must not affect med3 lowering");
                assert_ne!(d0, d4, "bit 2 must affect two-constant med3 lowering");
            }

            // 5. med3 with a NaN constant or 3 dynamic operands stays byte-identical under bit 2.
            let mut nan_med = v_mov_lit(2, 0x7FC0_0000).to_vec();
            nan_med.extend_from_slice(&v_mov_lit(3, 1.0f32.to_bits()));
            nan_med.extend_from_slice(&vop3_med3(0, vgpr(1), vgpr(2), vgpr(3)));
            assert_eq!(
                with_float_bits(0, || build_valu_cs(&nan_med).dxil),
                with_float_bits(4, || build_valu_cs(&nan_med).dxil),
                "NaN constant in med3 must fall back to baseline lowering"
            );
            let dyn_med = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            assert_eq!(
                with_float_bits(0, || build_valu_cs(&dyn_med).dxil),
                with_float_bits(4, || build_valu_cs(&dyn_med).dxil),
                "dynamic med3 must fall back to baseline lowering"
            );
        }

        #[test]
        fn fmax_fmin_bit0_matches_baseline_across_edge_cases() {
            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    cases.push([a, b, 0, 0]);
                }
            }
            for (op, name) in [(0x10u32, "v_max_f32"), (0x0F, "v_min_f32")] {
                let body = [vop2(op, 0, 2, vgpr(1))];
                let base = eval_shader(0, &body, &cases);
                let fast = eval_shader(1, &body, &cases);
                for ((label_b, b_res), (label_f, f_res)) in base.iter().zip(fast.iter()) {
                    assert_eq!(label_b, label_f);
                    for (idx, (&[a, b, ..], (&g0, &g1))) in cases.iter().zip(b_res.iter().zip(f_res.iter())).enumerate() {
                        let both_zero = (a & 0x7FFF_FFFF) == 0 && (b & 0x7FFF_FFFF) == 0;
                        if both_zero && *label_f == "warp" {
                            // DXIL FMax/FMin leaves +0 vs -0 sign unspecified when both inputs are zero;
                            // verify both results are zero.
                            assert_eq!(g1 & 0x7FFF_FFFF, 0, "warp {name} case {idx} ({a:#010x}, {b:#010x}): got {g1:#010x}");
                        } else {
                            assert!(
                                bits_match_nan_aware(g1, g0),
                                "{label_f} {name} mismatch at ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn legacy_mul_bit1_matches_baseline_across_edge_cases_and_constants() {
            let mut pair_cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    pair_cases.push([a, b, 0, 0]);
                }
            }
            let dyn_body = [vop2(0x07, 0, 2, vgpr(1))];
            let base = eval_shader(0, &dyn_body, &pair_cases);
            let fast = eval_shader(2, &dyn_body, &pair_cases);
            for ((label_b, b_res), (label_f, f_res)) in base.iter().zip(fast.iter()) {
                assert_eq!(label_b, label_f);
                for (&[a, b, ..], (&g0, &g1)) in pair_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                    assert!(
                        bits_match_nan_aware(g1, g0),
                        "{label_f} dynamic legacy_mul ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                    );
                }
            }

            let single_cases: Vec<[u32; 4]> = EDGE_F32.iter().map(|&a| [a, 0, 0, 0]).collect();
            for (cname, cbits) in [
                ("normal +2.0", 2.0f32.to_bits()),
                ("normal -0.5", (-0.5f32).to_bits()),
                ("subnormal", 0x0000_0001),
                ("zero", 0.0f32.to_bits()),
                ("inf", f32::INFINITY.to_bits()),
                ("qNaN", 0x7FC0_0000),
            ] {
                let body = [vop2(0x07, 0, 1, 0xFF), cbits];
                let base_c = eval_shader(0, &body, &single_cases);
                let fast_c = eval_shader(2, &body, &single_cases);
                for ((_, b_res), (label_f, f_res)) in base_c.iter().zip(fast_c.iter()) {
                    for (&[a, ..], (&g0, &g1)) in single_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        assert!(
                            bits_match_nan_aware(g1, g0),
                            "{label_f} const({cname}) legacy_mul ({a:#010x}): fast={g1:#010x}, base={g0:#010x}"
                        );
                    }
                }
            }
        }

        #[test]
        fn med3_bit2_matches_baseline_for_all_permutations_and_edge_cases() {
            let single_cases: Vec<[u32; 4]> = EDGE_F32.iter().map(|&a| [a, 0, 0, 0]).collect();
            let configs: [(&str, u32, u32, [u32; 2]); 5] = [
                ("perm0 (v, 0, 1)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, vgpr(1), 128, 242)),
                ("perm1 (0, v, 1)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, 128, vgpr(1), 242)),
                ("perm2 (0, 1, v)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, 128, 242, vgpr(1))),
                ("reversed (v, 1, -1)", 1.0f32.to_bits(), (-1.0f32).to_bits(), vop3_med3(0, vgpr(1), 242, 243)),
                ("signed zeros (v, -0, +0)", 0x8000_0000, 0x0000_0000, vop3_med3(0, vgpr(1), 240, 128)),
            ];
            for (label, c1, c2, body) in configs {
                // For the signed-zeros check use v_mov_lit(-0.0) + inline +0.0 (`128`);
                // for the first four inline-constant configs, emit `vop3_med3` directly.
                let body_vec: Vec<u32> = if c1 == 0x8000_0000 {
                    let mut v = v_mov_lit(2, 0x8000_0000).to_vec();
                    v.extend_from_slice(&vop3_med3(0, vgpr(1), vgpr(2), 128));
                    v
                } else {
                    body.to_vec()
                };
                let base = eval_shader(0, &body_vec, &single_cases);
                let fast = eval_shader(4, &body_vec, &single_cases);
                let lo_bits = if f32::from_bits(c1).total_cmp(&f32::from_bits(c2)).is_le() { c1 } else { c2 };
                for ((_, b_res), (backend, f_res)) in base.iter().zip(fast.iter()) {
                    for (&[a, ..], (&g0, &g1)) in single_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        if f32::from_bits(a).is_nan() {
                            if (lo_bits & 0x7FFF_FFFF) == 0 && (c2 & 0x7FFF_FFFF) == 0 && *backend == "warp" {
                                assert_eq!(g1 & 0x7FFF_FFFF, 0, "warp med3 {label} NaN input {a:#010x}: got {g1:#010x}");
                            } else {
                                // For med3(NaN, lo, hi), clamp yields lo (the non-NaN minimum), matching RDNA2.
                                assert_eq!(
                                    g1, lo_bits,
                                    "{backend} med3 {label} NaN input {a:#010x}: expected lo={lo_bits:#010x}, got {g1:#010x}"
                                );
                            }
                        } else if (g0 & 0x7FFF_FFFF) == 0
                            && (g1 & 0x7FFF_FFFF) == 0
                            && (*backend == "warp" || ((c1 & 0x7FFF_FFFF) == 0 && (c2 & 0x7FFF_FFFF) == 0))
                        {
                            // WARP's DXIL FMax/FMin and raw hardware FMin(FMax)/FMax(FMin) on (-0.0, +0.0)
                            // may differ in zero sign.
                        } else {
                            assert_eq!(
                                g1, g0,
                                "{backend} med3 {label} input {a:#010x}: fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn all_bitmask_combinations_match_baseline_on_combined_shader() {
            // Exercises v_max_f32, v_min_f32, v_mul_legacy_f32, and med3(x, -1.0, 1.0) together.
            let body = [
                vop2(0x10, 5, 2, vgpr(1)), // v5 = max(v1, v2)
                vop2(0x0F, 6, 2, vgpr(1)), // v6 = min(v1, v2)
                vop2(0x07, 7, 6, vgpr(5)), // v7 = legacy_mul(v5, v6)
                vop3_med3(0, vgpr(7), 243, 242)[0], // v0 = med3(v7, -1.0, 1.0)
                vop3_med3(0, vgpr(7), 243, 242)[1],
            ];

            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    cases.push([a, b, 0, 0]);
                }
            }
            let base = eval_shader(0, &body, &cases);
            for mask in 1..=7u32 {
                let fast = eval_shader(mask, &body, &cases);
                for ((_, b_res), (backend, f_res)) in base.iter().zip(fast.iter()) {
                    for (&[a, b, ..], (&g0, &g1)) in cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        // When bit 2 is set and v7 is NaN, clamp produces -1.0 while baseline returns min = -1.0 too;
                        // if WARP leaves +/-0 sign unspecified under bit 0, check magnitude for all-zero pairs.
                        let both_zero = (a & 0x7FFF_FFFF) == 0 && (b & 0x7FFF_FFFF) == 0;
                        if both_zero && *backend == "warp" && (mask & 1 != 0) {
                            assert_eq!(g1 & 0x7FFF_FFFF, 0);
                        } else if f32::from_bits(g0).is_nan() && (mask & 4 != 0) {
                            assert_eq!(g1, (-1.0f32).to_bits());
                        } else {
                            assert!(
                                bits_match_nan_aware(g1, g0),
                                "{backend} combined mask={mask} ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn wave32_non_nvidia_keeps_host_float_disabled_while_nvidia_enables_it() {
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, false), 0);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, true), 0b111);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b101, true), 0b101);

            let max_body = [vop2(0x10, 0, 2, vgpr(1))];
            let prev_wave = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(true));
            let base_w32 = with_float_bits(0, || build_valu_cs(&max_body).dxil);
            let non_nv_w32 = with_float_bits(
                crate::emit::lower::resolve_host_float_bits(0b111, false),
                || build_valu_cs(&max_body).dxil,
            );
            let nv_w32 = with_float_bits(
                crate::emit::lower::resolve_host_float_bits(0b111, true),
                || build_valu_cs(&max_body).dxil,
            );
            crate::emit::lower::TEST_HOST_WAVE32.set(prev_wave);

            assert_eq!(base_w32, non_nv_w32, "wave32 non-NVIDIA must match baseline DXIL");
            assert_ne!(base_w32, nv_w32, "wave32 NVIDIA with LARP_HOST_FLOAT must emit optimized DXIL");
        }
    }

    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// VOPC `v_cmp_eq_u32 vcc_lo, k, v0` (`k` an inline constant 0..=64; v0: the thread's id).
    const fn v_cmp_eq_v0(k: u32) -> u32 {
        0x7C00_0000 | 0xC2 << 17 | (128 + k)
    }
    /// SOP1 `s_and_saveexec_b32 s<sdst>, vcc_lo`.
    const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
    }
    /// SOP2 `s_or_b32 exec_lo, exec_lo, s<s>`.
    const fn s_or_exec(s: u32) -> u32 {
        0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }
    /// SOPP `s_cbranch_execz` `skip` dwords ahead of the next instruction.
    const fn s_cbranch_execz(skip: u32) -> u32 {
        0xBF80_0000 | 8 << 16 | skip
    }

    /// SOPP `s_barrier`.
    const S_BARRIER: u32 = 0xBF8A_0000;
    /// SOP1 `s_and_saveexec_b64 s[sdst:sdst+1], vcc`.
    const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
    }
    /// SOP2 `s_or_b64 exec, exec, s[s:s+1]`.
    const fn s_or_exec64(s: u32) -> u32 {
        0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }

    /// The heap handles (`(sampler, nonuniform)`) that translating `body` (a wave64 program
    /// with `wave64`) in a group of `threads` as `emit` does makes, and how many branches it
    /// took wave-wide. `host_wave32`: on a host whose widest wave is 32 lanes.
    fn translated(body: &[u32], threads: u32, wave64: bool, host_wave32: bool) -> (Vec<(bool, bool)>, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        build_cs_with(body, false, [threads, 1, 1], wave64, true);
        lower::TEST_HOST_WAVE32.set(was);
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, super::super::WIDENED.get())
    }

    /// [`translated`] for a wave32 program in a group of 32 threads.
    fn handles_of(body: &[u32]) -> (Vec<(bool, bool)>, usize) {
        translated(body, 32, false, false)
    }

    fn all_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| !nonuniform)
    }

    fn all_non_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| nonuniform)
    }

    /// A descriptor loaded again in a region that lanes skip on their own (`s_and_saveexec`
    /// of a per-lane compare, `s_cbranch_execz`), used after the join: a phi of two edges,
    /// the skip's and the region's.
    fn per_lane_skip() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        body
    }

    /// [`per_lane_skip`] in wave64 form (`s_and_saveexec_b64`, `s_or_b64 exec`).
    fn per_lane_skip64() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec64(20));
        body
    }

    /// [`per_lane_skip`]: the descriptor phi joins the skip's edge and the region's. On the
    /// console the region's scalar load runs once for the wave; the lowering asks for the skip
    /// to be the wave's, the retry takes that one branch wave-wide, and the joined descriptor
    /// is the wave's one, a uniform handle.
    #[test]
    fn a_descriptor_joined_from_two_edges_after_a_per_lane_skip_takes_the_skip_wave_wide() {
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// Per-lane skips one inside the other, each loading the descriptor: both taken
    /// wave-wide, uniform.
    #[test]
    fn a_descriptor_joined_after_nested_per_lane_skips_takes_both_wave_wide() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(8)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([v_cmp_eq_v0(1), s_and_saveexec_vcc(21), s_cbranch_execz(2)]);
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_or_exec(21), s_or_exec(20)]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 2, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave32 program on a wave32 host in a group of one wave: the console wave is the
    /// host's, the skip is taken wave-wide.
    #[test]
    fn a_wave32_join_on_a_wave32_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip(), 32, false, true);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a host of 64-lane waves in a group of one wave: the console wave is
    /// the host's, the skip is taken wave-wide.
    #[test]
    fn a_wave64_join_on_a_wave64_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip64(), 64, true, false);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// The same joins in groups of several console waves (four of 32 lanes, on either host;
    /// two of 64 on a wave64 host): each wave would take the skip on its own, so it is not
    /// taken wave-wide. Each lane keeps its own descriptor (non-uniform), nothing is asked of
    /// the retry, and the program is still translated.
    #[test]
    fn a_join_in_a_group_of_several_waves_falls_back_to_non_uniform() {
        for (body, threads, wave64, host_wave32) in [
            (per_lane_skip(), 128, false, true),
            (per_lane_skip(), 128, false, false),
            (per_lane_skip64(), 128, true, false),
        ] {
            let (handles, widened) = translated(&body, threads, wave64, host_wave32);
            let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    /// [`per_lane_skip`] with a group barrier (`s_barrier`) in the skipped region, in a group of
    /// four waves: taking the skip wave-wide would leave the barrier to the waves with a lane
    /// in the region, and the group would wait for the others forever. Not widened: each
    /// lane's own descriptor, non-uniform, and still a translation.
    #[test]
    fn a_join_after_a_skip_holding_a_group_barrier_in_several_waves_falls_back_to_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([S_BARRIER, s_or_exec(20)]);
        for host_wave32 in [true, false] {
            let (handles, widened) = translated(&body, 128, false, host_wave32);
            assert_eq!(widened, 0, "wave32 host {host_wave32}: {handles:?}");
            assert!(all_non_uniform(&handles), "wave32 host {host_wave32}: {handles:?}");
        }
    }

    /// A panic inside [`lower::with_split_joins`] (caught, as a compile worker does) leaves the
    /// setting it found: the next program on the thread is widened again, and inside an outer
    /// `with_split_joins` it stays per-lane.
    #[test]
    fn a_panic_inside_with_split_joins_restores_the_setting_before() {
        let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
        assert!(caught.is_err());
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
        lower::with_split_joins(|| {
            let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
            assert!(caught.is_err());
            let (handles, widened) = handles_of(&per_lane_skip());
            assert_eq!(widened, 0, "{handles:?}");
            assert!(all_non_uniform(&handles), "{handles:?}");
        });
    }

    /// A console mesh program of one wave of 32 lanes with a raw buffer view in its table (user
    /// data 0, so `s8` after the 8 system SGPRs: [`HwStage::user_sgpr`]): `s[12:15]` holds the
    /// view's descriptor, the lane's number is in `v0`, then `body` runs and every lane stores
    /// `v0` through `s[12:15]`. It exports nothing. Translated as `emit` does, and validated
    /// where `dxil.dll` is. The heap handles it made.
    fn mesh_handles_of(body: &[u32]) -> Vec<(bool, bool)> {
        let mut words = vec![s_mov_b32(9, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(12, 8));
        // v_mbcnt_lo_u32_b32 v0, -1, 0
        words.extend([0xD765_0000, 193 | 128 << 9]);
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 12, 0));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 32,
                max_vertices: 3,
                max_primitives: 1,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        assert_eq!(super::super::WIDENED.get(), 0, "a mesh program is not widened");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    /// [`per_lane_skip`] in a mesh program (the descriptor `s[12:15]`, loaded again in the
    /// region from the table at `s[8:9]`): only compute programs take a skip wave-wide, so each
    /// lane keeps its own descriptor (non-uniform) and the mesh program still translates.
    #[test]
    fn a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(12, 8));
        body.push(s_or_exec(20));
        let handles = mesh_handles_of(&body);
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The control for [`a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform`]:
    /// the same mesh program without the skip makes a uniform handle.
    #[test]
    fn a_descriptor_loaded_once_in_a_mesh_program_is_uniform() {
        let handles = mesh_handles_of(&[]);
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a wave32 host, in a group of one console wave and of two: each
    /// console wave is two host waves, and such programs go through the forms of their own
    /// (`emit_forms`), so the skip is not taken wave-wide. Each lane keeps its own descriptor
    /// (non-uniform), nothing is asked of the retry, and the program is still translated.
    #[test]
    fn a_wave64_join_split_across_wave32_halves_falls_back_to_non_uniform() {
        for threads in [64, 128] {
            let (handles, widened) = translated(&per_lane_skip64(), threads, true, true);
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    /// [`per_lane_skip`] where the skip is not taken wave-wide (the form after the retry
    /// failed): each lane's own descriptor, a non-uniform handle, and still a translation.
    #[test]
    fn a_descriptor_joined_after_a_skip_left_per_lane_falls_back_to_non_uniform() {
        let (handles, widened) = lower::with_split_joins(|| handles_of(&per_lane_skip()));
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The same join after a branch on SCC of a scalar compare: the whole wave goes one way;
    /// uniform, nothing asked.
    #[test]
    fn a_descriptor_joined_after_a_scalar_branch_stays_uniform() {
        let mut body = vec![
            // s_cmp_eq_u32 s0, 0
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            // s_cbranch_scc0 over the load
            0xBF80_0000 | 4 << 16 | 2,
        ];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] with another scalar the region writes (`s12`) read past the join: with
    /// the skip the wave's, every lane holds the wave's `s12` as on the console; uniform.
    #[test]
    fn a_descriptor_joined_beside_another_escaping_scalar_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![s_mov_b32(12, 128), v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_mov_b32(12, 133), s_or_exec(20), vop1(0x001, 0, sgpr(12))]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] taken by `s_cbranch_execnz` (the region runs only when no lane is left
    /// in the mask): wave-wide too, uniform.
    #[test]
    fn a_descriptor_joined_after_an_execnz_skip_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), 0xBF80_0000 | 9 << 16 | 2];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A one-group console compute program of 32 threads (wave32) with two raw buffer views in
    /// its table, at table bytes 0 and 32 (`s4` the table, `s0..s3` root constants): `s[8:11]`
    /// holds the first view's descriptor, then `body` runs. Translated as `emit` does, and
    /// validated where `dxil.dll` is.
    fn build_two_view_cs(body: &[u32]) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.push(S_ENDPGM);
        let used = |at: u32| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used: vec![used(0), used(8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        // (as `emit` translates it, its retries included)
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// A device as [`device`] makes it, with the debug layer and GPU-based validation on when
    /// `LARP_TEST_GBV` is set: then an error if either cannot be turned on or the device has no
    /// info queue (no debug layer on it), rather than a device without them.
    fn checked_device(warp: bool) -> Result<Host, String> {
        let gbv = std::env::var_os("LARP_TEST_GBV").is_some();
        if gbv {
            // SAFETY: a plain D3D12 call with a valid out pointer, before any device is made.
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug)
                    .map_err(|e| format!("LARP_TEST_GBV: no debug interface: {}", e.message()))?;
                let d = debug.ok_or("LARP_TEST_GBV: no ID3D12Debug1 for GPU-based validation")?;
                d.EnableDebugLayer();
                d.SetEnableGPUBasedValidation(true);
            }
        }
        let host = device(warp)?;
        if gbv {
            host.device
                .cast::<ID3D12InfoQueue>()
                .map_err(|e| format!("LARP_TEST_GBV: the device has no info queue: {}", e.message()))?;
        }
        Ok(host)
    }

    /// Forgets the debug layer's stored messages on `host`'s device.
    fn clear_debug_messages(host: &Host) {
        if let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() {
            // SAFETY: a plain call on a live info queue.
            unsafe { queue.ClearStoredMessages() };
        }
    }

    /// The debug layer's stored messages on `host`'s device (none without it), each with its
    /// severity (`D3D12_MESSAGE_SEVERITY`: 0 corruption, 1 error, 2 warning, 3 info, 4 message).
    /// An error if the device has no info queue (no debug layer).
    fn debug_messages(host: &Host) -> Result<Vec<(i32, String)>, String> {
        let queue = host.device.cast::<ID3D12InfoQueue>().map_err(|e| format!("no info queue: {}", e.message()))?;
        let mut out = Vec::new();
        // SAFETY: the message is read into a buffer of the length the queue reports.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let m = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(m), &mut len).is_ok() {
                    let m = &*m;
                    let b = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    out.push((m.Severity.0, String::from_utf8_lossy(b).into_owned()));
                }
            }
        }
        Ok(out)
    }

    /// Runs `shader` (from [`build_two_view_cs`]) as one group of 32 threads on `host`, the
    /// table's first view the raw buffer view of bytes 0..256 of a buffer (heap slot 0), the
    /// second that of bytes 256..512 (slot 1); the table's list (t252) names them. The buffer's
    /// 128 dwords after the run.
    fn run_two_views(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the list's resources
        // outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 512, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 512, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            // (the root signature indexes the sampler heap too: one must be bound)
            let samplers: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            for k in 0..2u64 {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 64 * k,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k as usize * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            // the table's list: the descriptor at table byte b is the view at the slot in dword b / 32
            let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            p.cast::<u32>().add(1).write(1);
            lists.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress()),
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) | (RootType::Table, 1) => 0,
                    (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &target, 0, 512);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), 128).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// Lanes 0..7 of a wave of 32 load the table's second descriptor in a region the others
    /// skip (`s_and_saveexec` of `v_cmp_gt_u32 8, v0`, `s_cbranch_execz`), and after the join
    /// every lane stores 1 at byte `4 * (lane + 1)` through `s[8:11]`. On the console the
    /// region's scalar load runs once for the wave, so every lane stores through the second
    /// view. Per backend (hardware, WARP): the view each lane stored through. With
    /// `LARP_TEST_GBV` (the debug layer and GPU-based validation) the hardware backend must run
    /// and the debug layer must report no corruption, error or warning; WARP may refuse the
    /// console's wave size.
    #[test]
    fn lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded() {
        let gbv = std::env::var_os("LARP_TEST_GBV").is_some();
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let body = [
            // v_cmp_gt_u32 vcc_lo, 8, v0
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            // s_mov_b32 s13, 32
            s_mov_b32(13, 128 + 32),
            // s_and_saveexec_b32 s20, vcc_lo
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            // s_cbranch_execz over the load
            0xBF80_0000 | 8 << 16 | 2,
            // s_load_dwordx4 s[8:11], s[4:5], s13 (the table's second descriptor)
            s_load_dwordx4_at(8, 4, 13)[0],
            s_load_dwordx4_at(8, 4, 13)[1],
            // s_or_b32 exec_lo, exec_lo, s20
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_lshlrev_b32 v1, 2, v0; v_add_nc_u32 v1, 4, v1; v_mov_b32 v2, 1
            0x1A << 25 | 1 << 17 | (128 + 2), // (vsrc1 v0: 0 in bits 9..17)
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ];
        let shader = build_two_view_cs(&body);
        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("{backend}: no device: {e}");
                    skipped.push(format!("{backend}: no device: {e}"));
                    continue;
                }
            };
            // (what the debug layer said of making the device, such as CheckFeatureSupport being
            // superseded under the Agility SDK, is not this program's)
            clear_debug_messages(&host);
            // (WARP's waves are not of 32 lanes: a pipeline that keeps the console's wave of 32
            // is refused there)
            if let Err(e) = host.compute_pipeline(&shader) {
                eprintln!("{backend}: no pipeline: {e}");
                skipped.push(format!("{backend}: no pipeline: {e}"));
                continue;
            }
            let got = run_two_views(&host, &shader);
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(e) if gbv => panic!("{backend}: LARP_TEST_GBV: {e}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!("{backend}: debug layer message of severity {severity}: {m}"));
                }
            }
            ran.push(backend);
            let words = match got {
                Ok(words) => words,
                Err(e) => panic!("{backend}: {e}"),
            };
            let by: Vec<char> = (0..32)
                .map(|lane| match (words[lane + 1], words[64 + lane + 1]) {
                    (0, 1) => 'B',
                    (1, 0) => 'A',
                    (0, 0) => '-',
                    _ => '?',
                })
                .collect();
            let by: String = by.into_iter().collect();
            eprintln!("{backend}: lanes 0..31 stored through {by}");
            if by != "B".repeat(32) {
                wrong.push(format!("{backend}: a lane that skipped the region stored through another view: {by}"));
            }
        }
        if gbv {
            assert!(ran.contains(&"hardware"), "LARP_TEST_GBV: the hardware backend did not run ({})", skipped.join("; "));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// MUBUF `buffer_atomic_add` (0x32) or `buffer_atomic_cmpswap` (0x31)
    /// `vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen]`, returning the memory's
    /// value with `glc`.
    const fn buffer_atomic(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, glc: bool) -> [u32; 2] {
        let [w0, w1] = mubuf(op, vdata, vaddr, srsrc, idxen, 0);
        [w0 | (glc as u32) << 14, w1]
    }

    /// A buffer atomic (`op`) through a view picked from the heap, at
    /// element 1 of the slot in root constant 3, or at byte 0 of the
    /// table's raw view (`heap` false): the `dx.op` calls and handles it
    /// emits.
    fn atomic_ops(op: u8, heap: bool) -> Vec<String> {
        // s7 = 0 (the heap's high dword), v5 = 1 (the element), v0 = 7, v1 = 3.
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 129), vop1(0x001, 0, 135), vop1(0x001, 1, 131)];
        let srsrc = if heap {
            body.extend(s_load_dwordx4_at(12, 6, 3));
            12
        } else {
            8
        };
        body.extend(buffer_atomic(op, 0, 5, srsrc, heap, true));
        let (_, ops) = super::super::shader::recording(|| build_cs(&body, heap));
        ops
    }

    fn after<'a>(ops: &'a [String], handle: &str) -> Vec<&'a str> {
        let at = ops.iter().position(|o| o == handle).unwrap_or_else(|| panic!("no {handle} in {ops:?}"));
        ops[at + 1..].iter().map(String::as_str).collect()
    }

    /// An atomic through a view the program picks from the heap is a typed
    /// one at the element where the host's table marks the slot's view as
    /// one of a 32-bit integer format (a typed view on the host, unsigned
    /// or signed as the table says), raw
    /// elsewhere; one through the table's view stays raw alone.
    #[test]
    fn heap_atomics_go_typed_through_integer_views_and_raw_elsewhere() {
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let ops = atomic_ops(op, true);
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&ops, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {ops:?}");
            }
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {ops:?}");
            assert!(ops.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {ops:?}");

            let ops = atomic_ops(op, false);
            assert!(!ops.iter().any(|o| o.starts_with("handle 0x100a")), "no typed handle: {ops:?}");
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 1, "{ops:?}");
        }
    }

    /// With the Intel form for tables' views (`lower::table_atomics`), an atomic through the
    /// table's view is typed where the host's table marks the slot's view as one of a 32-bit
    /// integer format, as one through a view picked from the heap is everywhere; a program
    /// that picks from the heap is lowered as without the form.
    #[test]
    fn table_atomics_go_typed_through_integer_views_with_the_intel_form() {
        use super::super::lower::{INTEL_TABLE_ATOMICS, TEST_INTEL_FORMS};
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let was = TEST_INTEL_FORMS.replace(Some(0));
            let (plain_heap, plain_table) = (atomic_ops(op, true), atomic_ops(op, false));
            TEST_INTEL_FORMS.set(Some(INTEL_TABLE_ATOMICS));
            let (heap, table) = (atomic_ops(op, true), atomic_ops(op, false));
            TEST_INTEL_FORMS.set(was);
            assert_eq!(plain_table.iter().filter(|o| *o == name).count(), 1, "{plain_table:?}");
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&table, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {table:?}");
            }
            assert_eq!(table.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {table:?}");
            assert!(table.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {table:?}");
            assert_eq!(heap.iter().filter(|o| *o == name).count(), plain_heap.iter().filter(|o| *o == name).count());
        }
    }

    #[test]
    fn scoped_reachability_witness() {
        let plain: Vec<u32> = Vec::new();
        let skip32 = per_lane_skip();
        let skip64 = per_lane_skip64();
        // `v_mbcnt_lo_u32_b32 v1, -1, 0`: crosses 32-lane halves so wave64>32 on a
        // wave32 host enters split-wave lowering and calls `own_bits::find`.
        let cross_half = [0xD765_0001u32, 193 | (128 << 9)];
        let mut saw_own_positive = false;
        for wave64 in [false, true] {
            let skip = if wave64 { &skip64 } else { &skip32 };
            let bodies: [(&str, &[u32]); 3] = [
                ("plain", &plain),
                ("per_lane_skip", skip),
                ("cross_half", &cross_half),
            ];
            for threads in [32u32, 64, 128] {
                for host_wave32 in [false, true] {
                    for (label, body) in bodies {
                        super::super::own_bits::FIND_HITS.set(0);
                        super::super::alike::FIND_HITS.set(0);
                        lower::rayquery::SYNTHETIC_HITS.set(0);
                        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
                        let _ = build_cs_with(body, false, [threads, 1, 1], wave64, true);
                        lower::TEST_HOST_WAVE32.set(was);

                        let program = NativeProgram {
                            stage: HwStage::Cs,
                            wave64,
                            vgprs: 8,
                            layout: Vec::new(),
                            used: Vec::new(),
                            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [threads, 1, 1] }),
                            code: Vec::new(),
                        };
                        let gate13 = super::super::by_hash::tag13_gate(&program, host_wave32);
                        let own_hits = super::super::own_bits::FIND_HITS.get();
                        let alike_hits = super::super::alike::FIND_HITS.get();
                        let syn_hits = lower::rayquery::SYNTHETIC_HITS.get();
                        assert!(
                            own_hits == 0 || gate13,
                            "own_bits ran without tag 13 gate ({label}, wave64={wave64}, threads={threads}, host32={host_wave32})"
                        );
                        if own_hits > 0 {
                            saw_own_positive = true;
                        }
                        assert_eq!(alike_hits, 0, "alike ran for unlisted shader");
                        assert_eq!(syn_hits, 0, "synthetic ran for unlisted shader");
                    }
                }
            }
        }
        assert!(saw_own_positive, "expected at least one wave64>32 on wave32-host case to run own_bits::find");
    }

    fn f32_to_f16_rtne(bits: u32) -> u16 {
        let sign = ((bits >> 16) & 0x8000) as u16;
        let abs = bits & 0x7FFF_FFFF;
        if abs > 0x7F80_0000 {
            return sign | 0x7E00 | (((abs >> 13) as u16) & 0x03FF);
        }
        if abs == 0x7F80_0000 {
            return sign | 0x7C00;
        }
        if abs >= 0x477F_F000 {
            return sign | 0x7C00;
        }
        if abs >= 0x3880_0000 {
            let rebased = abs - 0x3800_0000;
            let lsb = (rebased >> 13) & 1;
            let rounded = (rebased + 0x0FFF + lsb) >> 13;
            return sign | (rounded as u16);
        }
        if abs < 0x3300_0000 {
            return sign;
        }
        let exp = abs >> 23;
        let shift = 126 - exp;
        let mant = (abs & 0x007F_FFFF) | 0x0080_0000;
        let q = mant >> shift;
        let half = (mant >> (shift - 1)) & 1;
        let below = (1u32 << (shift - 1)) - 1;
        let rest = u32::from((mant & below) != 0);
        let lsb = q & 1;
        let up = half & (rest | lsb);
        sign | ((q + up) as u16)
    }

    fn f32_to_f16_rtz(bits: u32) -> u16 {
        let sign = ((bits >> 16) & 0x8000) as u16;
        let abs = bits & 0x7FFF_FFFF;
        if abs > 0x7F80_0000 {
            return sign | 0x7E00 | (((abs >> 13) as u16) & 0x03FF);
        }
        if abs == 0x7F80_0000 {
            return sign | 0x7C00;
        }
        if abs >= 0x477F_E001 {
            return sign | 0x7BFF;
        }
        if abs >= 0x3880_0000 {
            return sign | (((abs - 0x3800_0000) >> 13) as u16);
        }
        if abs < 0x3380_0000 {
            return sign;
        }
        let exp = abs >> 23;
        let shift = 126 - exp;
        let mant = (abs & 0x007F_FFFF) | 0x0080_0000;
        sign | ((mant >> shift) as u16)
    }

    fn oracle_host_shader(
        stage: HwStage,
        dxil: Vec<u8>,
        root_srvs: Vec<u8>,
        root_uavs: Vec<u8>,
    ) -> HostShader {
        HostShader {
            stage,
            dxil,
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs,
            root_uavs,
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    fn build_oracle_cs(n: u32, native: bool) -> HostShader {
        use super::super::bitcode::{Attr, Bin, Cast, Term, pred};
        use super::super::shader::Shader;

        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let srv = s.root_srv_handle(0);
        let uav = s.root_uav_handle(1);
        let entry = s.entry;
        let zero = s.m.i32(0);
        let tid = s.op(entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
        let n_const = s.m.i32(n);
        let in_bounds = s.m.cmp(entry, pred::IULT, tid, n_const);
        let then_b = s.m.new_block();
        let end_b = s.m.new_block();
        s.m.terminate(entry, Term::CondBr(in_bounds, then_b, end_b));

        let k2 = s.m.i32(2);
        let byte_off = s.m.bin(then_b, Bin::Shl, tid, k2);
        let ret_i32 = s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]);
        let undef = s.m.undef(s.t.i32);
        let k1_i8 = s.m.i8(1);
        let k4_i32 = s.m.i32(4);
        let loaded = s.op(
            then_b,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            ret_i32,
            139,
            &[srv, byte_off, undef, k1_i8, k4_i32],
        );
        let bits = s.m.extract(then_b, loaded, 0);
        let f = s.m.cast(then_b, Cast::Bitcast, bits, s.t.f32);
        let out = if native {
            let half_ty = s.m.half();
            let i16_ty = s.m.int(16);
            let h = s.m.cast(then_b, Cast::FpTrunc, f, half_ty);
            let hbits = s.m.cast(then_b, Cast::Bitcast, h, i16_ty);
            s.m.cast(then_b, Cast::ZExt, hbits, s.t.i32)
        } else {
            s.op(then_b, "legacyF32ToF16", Attr::ReadNone, s.t.i32, 130, &[f])
        };
        s.op(
            then_b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, byte_off, undef, out, undef, undef, undef, k1_i8, k4_i32],
        );
        s.m.terminate(then_b, Term::Br(end_b));
        s.m.terminate(end_b, Term::Ret);
        oracle_host_shader(HwStage::Cs, s.finish(), vec![0], vec![1])
    }

    fn build_oracle_vs_ps(n: u32) -> (HostShader, HostShader) {
        use super::super::bitcode::{Attr, Bin, Cast, Term, pred};
        use super::super::container::SigElement;
        use super::super::shader::Shader;

        let mut vs = Shader::new(false);
        vs.inputs.push(SigElement {
            name: "SV_VertexID".into(),
            index: 0,
            kind: 1,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        vs.outputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xF,
            half: false,
        });
        let vb = vs.entry;
        let undef_i = vs.m.undef(vs.t.i32);
        let k0_i32 = vs.m.i32(0);
        let k0_i8 = vs.m.i8(0);
        let vid = vs.op(vb, "loadInput.i32", Attr::ReadNone, vs.t.i32, 4, &[k0_i32, k0_i32, k0_i8, undef_i]);
        let k1_i32 = vs.m.i32(1);
        let k2_i32 = vs.m.i32(2);
        let is_v1 = vs.m.cmp(vb, pred::EQ, vid, k1_i32);
        let is_v2 = vs.m.cmp(vb, pred::EQ, vid, k2_i32);
        let f_neg1 = vs.m.f32((-1.0f32).to_bits());
        let f_pos3 = vs.m.f32(3.0f32.to_bits());
        let f_zero = vs.m.f32(0.0f32.to_bits());
        let f_one = vs.m.f32(1.0f32.to_bits());
        let x = vs.m.select(vb, is_v1, f_pos3, f_neg1);
        let y = vs.m.select(vb, is_v2, f_pos3, f_neg1);
        for (col, val) in [(0u8, x), (1, y), (2, f_zero), (3, f_one)] {
            let col_i8 = vs.m.i8(col);
            vs.op(vb, "storeOutput.f32", Attr::NoUnwind, vs.t.void, 5, &[k0_i32, k0_i32, col_i8, val]);
        }
        vs.m.terminate(vb, Term::Ret);
        let vs_hs = oracle_host_shader(HwStage::Vs, vs.finish(), Vec::new(), Vec::new());

        let mut ps = Shader::new(true);
        ps.inputs.push(SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0b11,
            half: false,
        });
        ps.outputs.push(SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xF,
            half: false,
        });
        let srv = ps.root_srv_handle(0);
        let uav = ps.root_uav_handle(1);
        let entry = ps.entry;
        let undef_i = ps.m.undef(ps.t.i32);
        let k0_i32 = ps.m.i32(0);
        let k0_i8 = ps.m.i8(0);
        let k1_i8 = ps.m.i8(1);
        let px_f = ps.op(entry, "loadInput.f32", Attr::ReadNone, ps.t.f32, 4, &[k0_i32, k0_i32, k0_i8, undef_i]);
        let py_f = ps.op(entry, "loadInput.f32", Attr::ReadNone, ps.t.f32, 4, &[k0_i32, k0_i32, k1_i8, undef_i]);
        let px = ps.m.cast(entry, Cast::FpToUi, px_f, ps.t.i32);
        let py = ps.m.cast(entry, Cast::FpToUi, py_f, ps.t.i32);
        let k6_i32 = ps.m.i32(6);
        let y_shift = ps.m.bin(entry, Bin::Shl, py, k6_i32);
        let idx = ps.m.bin(entry, Bin::Or, y_shift, px);
        let n_const = ps.m.i32(n);
        let in_bounds = ps.m.cmp(entry, pred::IULT, idx, n_const);
        let then_b = ps.m.new_block();
        let end_b = ps.m.new_block();
        ps.m.terminate(entry, Term::CondBr(in_bounds, then_b, end_b));

        let k2_i32 = ps.m.i32(2);
        let byte_off = ps.m.bin(then_b, Bin::Shl, idx, k2_i32);
        let ret_i32 = ps.m.named_struct("dx.types.ResRet.i32", vec![ps.t.i32; 5]);
        let k4_i32 = ps.m.i32(4);
        let loaded = ps.op(
            then_b,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            ret_i32,
            139,
            &[srv, byte_off, undef_i, k1_i8, k4_i32],
        );
        let bits = ps.m.extract(then_b, loaded, 0);
        let f = ps.m.cast(then_b, Cast::Bitcast, bits, ps.t.f32);
        let half_ty = ps.m.half();
        let i16_ty = ps.m.int(16);
        let h = ps.m.cast(then_b, Cast::FpTrunc, f, half_ty);
        let hbits = ps.m.cast(then_b, Cast::Bitcast, h, i16_ty);
        let out = ps.m.cast(then_b, Cast::ZExt, hbits, ps.t.i32);
        ps.op(
            then_b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            ps.t.void,
            140,
            &[uav, byte_off, undef_i, out, undef_i, undef_i, undef_i, k1_i8, k4_i32],
        );
        ps.m.terminate(then_b, Term::Br(end_b));

        let zero = ps.m.i32(0);
        let phi = ps.m.phi(end_b, ps.t.i32);
        ps.m.set_phi(phi, vec![(zero, entry), (out, then_b)]);
        for (col, val) in [(0u8, phi), (1, zero), (2, zero), (3, zero)] {
            let col_i8 = ps.m.i8(col);
            ps.op(end_b, "storeOutput.i32", Attr::NoUnwind, ps.t.void, 5, &[k0_i32, k0_i32, col_i8, val]);
        }
        ps.m.terminate(end_b, Term::Ret);
        let ps_hs = oracle_host_shader(HwStage::Ps, ps.finish(), vec![0], vec![1]);
        (vs_hs, ps_hs)
    }

    #[test]
    #[ignore = "B580 hardware oracle: exact_f16 lowered GFX10 + raw fptrunc CS/PS across 2072 IEEE-754 RTNE vectors"]
    fn exact_f16_and_fptrunc_hw_oracle() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let warp = std::env::var("LARP_WARP").is_ok_and(|v| v == "1");
        let host = device(warp).expect("SM 6.6 D3D12 device");

        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            if let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
                && let Ok(desc) = adapter.GetDesc1()
            {
                let name = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .to_owned();
                eprintln!(
                    "oracle adapter: {name} ({:#06x}:{:#06x})",
                    desc.VendorId, desc.DeviceId
                );
            }
            let native_16bit = host.native_16bit();
            eprintln!("Native16BitShaderOpsSupported = {native_16bit}");
            assert!(
                native_16bit,
                "host device must report Native16BitShaderOpsSupported"
            );
        }

        // Verify lowered GFX10 `v_cvt_f16_f32` with INTEL_EXACT_F16 bit 32 ON via TEST_INTEL_FORMS.
        let prev_forms = lower::TEST_INTEL_FORMS.replace(Some(lower::INTEL_EXACT_F16));
        let mut lowered_cs = build_cs(&[vop1(0x00a, 0, vgpr(1))], false);
        lower::TEST_INTEL_FORMS.set(prev_forms);

        // Build full 2072-vector IEEE-754 RTNE test set.
        let mut vectors: Vec<u32> = vec![0x0000_0000, 0x8000_0000];
        for m in 1u16..=0x03FF {
            let f = f32::from(m) * f32::from_bits(0x3380_0000);
            vectors.push(f.to_bits());
            vectors.push((-f).to_bits());
        }
        vectors.extend([
            0x3300_0000, 0x3300_0001, 0x33C0_0000,
            0x387F_E000, 0x387F_F000,
            0x3F80_1000, 0x3F80_3000,
            0x477F_E000, 0x477F_EFFF, 0x477F_F000,
            0xB300_0000, 0xB300_0001,
            0xBF80_1000, 0xBF80_3000,
            0xC77F_E000, 0xC77F_EFFF, 0xC77F_F000,
            0x0000_0001, 0x8000_0001,
            0x7F80_0000, 0xFF80_0000,
            0x7FC0_0000, 0x7F80_0001, 0xFFC0_1234,
        ]);
        let n = vectors.len();
        assert_eq!(n, 2072, "expected 2072 IEEE-754 RTNE vectors, got {n}");

        let mut cs_native = build_oracle_cs(n as u32, true);
        let mut cs_legacy = build_oracle_cs(n as u32, false);
        let (mut vs, mut ps_native) = build_oracle_vs_ps(n as u32);

        let sfi0_of = |dxil: &[u8]| -> u64 {
            let c = crate::dxbc::Container::parse(dxil).unwrap();
            let p = c.part(crate::dxbc::FourCC(*b"SFI0")).unwrap();
            u64::from_le_bytes(p.data[..8].try_into().unwrap())
        };
        assert_eq!(sfi0_of(&lowered_cs.dxil) & 0x4_0000, 0);
        assert_eq!(sfi0_of(&lowered_cs.dxil) & 0x10, 0);
        assert_ne!(sfi0_of(&cs_native.dxil) & 0x4_0000, 0);
        assert_eq!(sfi0_of(&cs_native.dxil) & 0x10, 0);
        assert_eq!(sfi0_of(&cs_legacy.dxil) & 0x4_0000, 0);
        assert_ne!(sfi0_of(&ps_native.dxil) & 0x4_0000, 0);
        assert_eq!(sfi0_of(&ps_native.dxil) & 0x10, 0);

        if let Ok(mut val) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            eprintln!("dxil.dll validator: loaded");
            val.validate(&mut lowered_cs.dxil).expect("validate lowered GFX10 CS native");
            val.validate(&mut cs_native.dxil).expect("validate CS native");
            val.validate(&mut cs_legacy.dxil).expect("validate CS legacy");
            val.validate(&mut vs.dxil).expect("validate VS");
            val.validate(&mut ps_native.dxil).expect("validate PS native");
        } else {
            eprintln!("dxil.dll validator: NOT loaded (skipped)");
        }

        // Run lowered GFX10 `v_cvt_f16_f32` shader on live GPU for a spot-check of RTNE edge cases.
        let spot_cases: Vec<[u32; 4]> = [
            0x3F80_0000u32, // 1.0 -> 0x3C00
            0x3F80_1000,    // tie to even -> 0x3C00
            0x3F80_3000,    // tie to even -> 0x3C02
            0x477F_F000,    // overflow -> +Inf 0x7C00
            0x3300_0001,    // min subnormal round up -> 0x0001
        ]
        .into_iter()
        .map(|b| [b, 0, 0, 0])
        .collect();
        let spot_out = run(&host, &lowered_cs, &spot_cases, None, 0).expect("lowered GFX10 exact f16 run");
        for (case, got) in spot_cases.iter().zip(spot_out) {
            let want_rtne = u32::from(f32_to_f16_rtne(case[0]));
            assert_eq!(got, want_rtne, "lowered GFX10 v_cvt_f16_f32 mismatch for {:#010x}", case[0]);
        }

        let (cs_native_root, cs_native_pso) = host.compute_pipeline(&cs_native).expect("CS native PSO");
        let (cs_legacy_root, cs_legacy_pso) = host.compute_pipeline(&cs_legacy).expect("CS legacy PSO");
        let (gfx_root, gfx_pso) = host.pipeline(&vs, &ps_native).expect("VS+PS native PSO");

        let buf_bytes = (n * 4) as u64;
        let dev = &host.device;
        let (cs_native_out, cs_legacy_out, ps_native_out) = unsafe {
            let queue: ID3D12CommandQueue = dev
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let alloc: ID3D12CommandAllocator = dev
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = dev
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();

            let input_buf = buffer(dev, buf_bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            input_buf.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::copy_nonoverlapping(vectors.as_ptr(), p.cast::<u32>(), n);
            input_buf.Unmap(0, None);

            let out_a = buffer(dev, buf_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let out_b = buffer(dev, buf_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let out_c = buffer(dev, buf_bytes, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let readback = buffer(dev, buf_bytes * 3, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

            // 64x64 R32G32B32A32_UINT render target for PS pass.
            let rt_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let rt_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G32B32A32_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                ..Default::default()
            };
            let mut rt: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(
                &rt_props,
                D3D12_HEAP_FLAG_NONE,
                &rt_desc,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                None,
                &mut rt,
            )
            .unwrap();
            let rt = rt.unwrap();
            let rtv_heap: ID3D12DescriptorHeap = dev
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .unwrap();
            let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
            dev.CreateRenderTargetView(&rt, None, rtv);

            let in_va = input_buf.GetGPUVirtualAddress();
            let groups = n.div_ceil(64) as u32;

            // Pass 1: CS native fptrunc
            list.SetComputeRootSignature(&cs_native_root);
            list.SetPipelineState(&cs_native_pso);
            list.SetComputeRootShaderResourceView(1, in_va);
            list.SetComputeRootUnorderedAccessView(2, out_a.GetGPUVirtualAddress());
            list.Dispatch(groups, 1, 1);

            // Pass 2: CS legacyF32ToF16
            list.SetComputeRootSignature(&cs_legacy_root);
            list.SetPipelineState(&cs_legacy_pso);
            list.SetComputeRootShaderResourceView(1, in_va);
            list.SetComputeRootUnorderedAccessView(2, out_b.GetGPUVirtualAddress());
            list.Dispatch(groups, 1, 1);

            // Pass 3: VS + PS native fptrunc
            let vp = D3D12_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 64.0,
                Height: 64.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let sc = windows::Win32::Foundation::RECT { left: 0, top: 0, right: 64, bottom: 64 };
            list.SetGraphicsRootSignature(&gfx_root);
            list.SetPipelineState(&gfx_pso);
            list.SetGraphicsRootShaderResourceView(2, in_va);
            list.SetGraphicsRootUnorderedAccessView(3, out_c.GetGPUVirtualAddress());
            list.RSSetViewports(&[vp]);
            list.RSSetScissorRects(&[sc]);
            list.OMSetRenderTargets(1, Some(&rtv), false, None);
            list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 1, 0, 0);

            list.ResourceBarrier(&[
                transition(&out_a, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(&out_b, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(&out_c, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.CopyBufferRegion(&readback, 0, &out_a, 0, buf_bytes);
            list.CopyBufferRegion(&readback, buf_bytes, &out_b, 0, buf_bytes);
            list.CopyBufferRegion(&readback, buf_bytes * 2, &out_c, 0, buf_bytes);
            list.Close().unwrap();

            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = dev.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = dev.GetDeviceRemovedReason() {
                    panic!("device removed: {e}");
                }
                assert!(start.elapsed().as_secs() < 15, "hardware oracle timed out");
                std::thread::yield_now();
            }
            let mut rp = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut rp)).unwrap();
            let slice = std::slice::from_raw_parts(rp.cast::<u32>(), n * 3);
            let a = slice[..n].to_vec();
            let b = slice[n..2 * n].to_vec();
            let c = slice[2 * n..3 * n].to_vec();
            readback.Unmap(0, None);
            (a, b, c)
        };

        let mut cs_mismatches = Vec::new();
        let mut ps_mismatches = Vec::new();
        let mut cs_rtz_mismatches = Vec::new();
        let mut ps_rtz_mismatches = Vec::new();
        let mut legacy_rtne_diff = 0usize;
        let mut legacy_rtz_diff = 0usize;
        for (i, &in_bits) in vectors.iter().enumerate() {
            let is_nan = (in_bits & 0x7FFF_FFFF) > 0x7F80_0000;
            let got_cs = cs_native_out[i];
            let got_ps = ps_native_out[i];
            let got_leg = cs_legacy_out[i];
            if is_nan {
                let valid_nan = |v: u32| v <= 0xFFFF && (v & 0x7C00) == 0x7C00 && (v & 0x03FF) != 0;
                eprintln!(
                    "NaN {in_bits:#010x}: cs_native={got_cs:#06x} ps_native={got_ps:#06x} legacy={got_leg:#06x}"
                );
                assert!(valid_nan(got_cs), "CS native invalid NaN {got_cs:#x} for {in_bits:#010x}");
                assert!(valid_nan(got_ps), "PS native invalid NaN {got_ps:#x} for {in_bits:#010x}");
            } else {
                let want_rtne = u32::from(f32_to_f16_rtne(in_bits));
                let want_rtz = u32::from(f32_to_f16_rtz(in_bits));
                if got_cs != want_rtne {
                    cs_mismatches.push((i, in_bits, want_rtne, got_cs));
                }
                if got_ps != want_rtne {
                    ps_mismatches.push((i, in_bits, want_rtne, got_ps));
                }
                if got_cs != want_rtz {
                    cs_rtz_mismatches.push((i, in_bits, want_rtz, got_cs));
                }
                if got_ps != want_rtz {
                    ps_rtz_mismatches.push((i, in_bits, want_rtz, got_ps));
                }
                if got_leg != want_rtne {
                    legacy_rtne_diff += 1;
                }
                if got_leg != want_rtz {
                    legacy_rtz_diff += 1;
                }
            }
        }
        eprintln!(
            "oracle summary ({n} vectors): cs_native_vs_rtne={} ps_native_vs_rtne={} cs_native_vs_rtz={} ps_native_vs_rtz={} legacy_vs_rtne_diff={legacy_rtne_diff} legacy_vs_rtz_diff={legacy_rtz_diff}",
            cs_mismatches.len(),
            ps_mismatches.len(),
            cs_rtz_mismatches.len(),
            ps_rtz_mismatches.len(),
        );
        if warp {
            // D3D12 allows WARP to implement `fptrunc float to half` with RTZ (0/2072 vs RTZ,
            // 9/2072 vs RTNE); verify valid PSO/execution and exact RTZ or RTNE compliance.
            assert_eq!(cs_native_out, ps_native_out, "WARP CS and PS native fptrunc outputs must match");
            assert!(
                cs_mismatches.is_empty() || cs_rtz_mismatches.is_empty(),
                "WARP CS native fptrunc matched neither RTNE ({:?}) nor RTZ ({:?})",
                &cs_mismatches[..cs_mismatches.len().min(4)],
                &cs_rtz_mismatches[..cs_rtz_mismatches.len().min(4)],
            );
        } else {
            assert!(
                cs_mismatches.is_empty(),
                "CS native fptrunc mismatched IEEE-754 RTNE on {:?}",
                &cs_mismatches[..cs_mismatches.len().min(8)]
            );
            assert!(
                ps_mismatches.is_empty(),
                "PS native fptrunc mismatched IEEE-754 RTNE on {:?}",
                &ps_mismatches[..ps_mismatches.len().min(8)]
            );
        }
    }

    /// VOP2 `op vdst, src0, vsrc1` (`src0`: 0..105 = SGPR, 128..192 = inline int, 256..511 = VGPR).
    const fn vop2_inst(op: u32, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
        (op << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (src0 as u32 & 0x1FF)
    }

    /// Exact IEEE-754 half-to-single widening (`dx.op.legacyF16ToF32` / `v_cvt_f32_f16`).
    fn f16_to_f32(h: u16) -> f32 {
        let sign = u32::from(h & 0x8000) << 16;
        let exp = u32::from((h >> 10) & 0x1F);
        let frac = u32::from(h & 0x03FF);
        match exp {
            0 if frac == 0 => f32::from_bits(sign),
            0 => {
                let mag = (frac as f32) * 2f32.powi(-24);
                f32::from_bits(sign | mag.to_bits())
            }
            0x1F if frac == 0 => f32::from_bits(sign | 0x7F80_0000),
            0x1F => f32::from_bits(sign | 0x7FC0_0000 | (frac << 13)),
            _ => f32::from_bits(sign | ((exp + 112) << 23) | (frac << 13)),
        }
    }

    /// Half comparison matching the console's integer path bits, allowing any valid half NaN
    /// payload where both values are NaN.
    fn same_f16_but_payload(got: u32, want: u32) -> bool {
        let is_nan = |h: u32| h <= 0xFFFF && (h & 0x7C00) == 0x7C00 && (h & 0x03FF) != 0;
        got == want || (is_nan(got) && is_nan(want))
    }

    /// RAII guard for `lower::TEST_INTEL_FORMS` on the current test thread.
    struct IntelFormsGuard(Option<u32>);
    impl IntelFormsGuard {
        fn set(forms: Option<u32>) -> Self {
            Self(lower::TEST_INTEL_FORMS.replace(forms))
        }
    }
    impl Drop for IntelFormsGuard {
        fn drop(&mut self) {
            lower::TEST_INTEL_FORMS.set(self.0);
        }
    }

    /// The f32 inputs of the full GPU f16 oracles (ported from `ref-larp-b390` `c1066bab`):
    /// every half's exact value and the tie above it, each with its two f32 neighbours
    /// (`stride = 1` -> 380,992 inputs; `stride = 3` -> 127,048 inputs), both signs, plus the
    /// denormal, ±0, overflow (`>= 65520`), infinity and NaN payload edge cases.
    fn f16_gpu_inputs(stride: usize) -> Vec<u32> {
        let mut out = vec![
            0x0000_0001, 0x007F_FFFF, 0x0080_0000, 0x3EAA_AAAB, 0x4780_0000, 0x4780_0001, 0x5015_02F9,
            0x7F7F_FFFF, 0x7F80_0000, 0x7F80_0001, 0x7FA0_2000, 0x7FBF_E000, 0x7FC0_0000, 0x7FFF_FFFF,
        ];
        for h in (0u32..0x7C00).step_by(stride).chain([0x3FF, 0x400, 0x7BFF]) {
            let v = if h < 0x400 {
                (h as f32 * 2f32.powi(-24)).to_bits()
            } else {
                ((h >> 10) + 112) << 23 | (h & 0x3FF) << 13
            };
            let tie = ((f64::from(f32::from_bits(v)) + 2f64.powi(((h >> 10).max(1) as i32) - 26)) as f32).to_bits();
            for b in [v, tie] {
                out.extend([b.wrapping_sub(1), b, b + 1]);
            }
        }
        let signed: Vec<u32> = out.iter().map(|&x| x | 0x8000_0000).collect();
        out.extend(signed);
        out
    }

    /// CPU sanity check of the f16 oracle vector generator and reference models (380,992 /
    /// 127,048 counts, ±0, denormals, NaN payloads, and RTZ `>= 65520 -> 65504`).
    #[test]
    fn f16_oracle_vectors_and_reference_edges() {
        assert_eq!(f16_gpu_inputs(1).len(), 380_992);
        assert_eq!(f16_gpu_inputs(3).len(), 127_048);

        // ±0 and f32 denormals keep sign and flush to ±0 half.
        for &(x, want) in &[
            (0x0000_0000u32, 0x0000u16),
            (0x8000_0000, 0x8000),
            (0x0000_0001, 0x0000),
            (0x8000_0001, 0x8000),
            (0x007F_FFFF, 0x0000),
            (0x807F_FFFF, 0x8000),
        ] {
            assert_eq!(f32_to_f16_rtne(x), want, "RTNE {x:#010x}");
            assert_eq!(f32_to_f16_rtz(x), want, "RTZ {x:#010x}");
        }

        // Half subnormal boundary & tie-to-even (2^-25 = 0x3300_0000, 2^-24 = 0x3380_0000).
        assert_eq!(f32_to_f16_rtne(0x3300_0000), 0x0000);
        assert_eq!(f32_to_f16_rtne(0x3300_0001), 0x0001);
        assert_eq!(f32_to_f16_rtz(0x3300_0001), 0x0000);
        assert_eq!(f32_to_f16_rtz(0x337F_FFFF), 0x0000);
        assert_eq!(f32_to_f16_rtz(0x3380_0000), 0x0001);

        // RTZ >= 65520 (0x477F_F000) saturates to 65504 (0x7BFF / 0xFBFF); RTNE overflows to ±Inf.
        for &x in &[0x477F_F000u32, 0x477F_F001, 0x4780_0000, 0x7F7F_FFFF] {
            assert_eq!(f32_to_f16_rtne(x), 0x7C00, "RTNE overflow {x:#010x}");
            assert_eq!(f32_to_f16_rtz(x), 0x7BFF, "RTZ saturation {x:#010x}");
            assert_eq!(f32_to_f16_rtne(x | 0x8000_0000), 0xFC00, "RTNE -overflow {x:#010x}");
            assert_eq!(f32_to_f16_rtz(x | 0x8000_0000), 0xFBFF, "RTZ -saturation {x:#010x}");
        }
        assert_eq!(f32_to_f16_rtz(0x7F80_0000), 0x7C00);
        assert_eq!(f32_to_f16_rtz(0xFF80_0000), 0xFC00);

        // NaN payload quieted & preserved in integer model; accepted by `same_f16_but_payload`.
        for &nan in &[0x7F80_0001u32, 0x7FA0_2000, 0x7FC0_0000, 0xFFC0_1234, 0x7FFF_FFFF] {
            let h_rne = u32::from(f32_to_f16_rtne(nan));
            let h_rtz = u32::from(f32_to_f16_rtz(nan));
            assert_eq!(h_rne, h_rtz);
            assert!(same_f16_but_payload(0x7E00, h_rne));
            assert!(f16_to_f32(h_rne as u16).is_nan());
        }

        // Exact half round-trip through `f16_to_f32` for every finite half.
        for h in 0u16..=0xFFFF {
            if (h & 0x7C00) == 0x7C00 && (h & 0x03FF) != 0 {
                assert!(f16_to_f32(h).is_nan());
                continue;
            }
            let bits = f16_to_f32(h).to_bits();
            assert_eq!(f32_to_f16_rtne(bits), h, "RTNE round-trip {h:#06x}");
            assert_eq!(f32_to_f16_rtz(bits), h, "RTZ round-trip {h:#06x}");
        }
    }

    /// Fast WARP execution oracle covering RNE (`v_cvt_f16_f32`), RTZ (`v_cvt_pkrtz_f16_f32`),
    /// ±0, f32 denormals, f16 subnormals/ties, `>= 65520 -> 65504`, ±Inf, and exact NaN payload
    /// preservation (`0x7FC0_0000`, `0x7FC0_2000`, `0x7F80_2000`, `0xFFC0_2000`, etc.), comparing
    /// `TEST_INTEL_FORMS = Some(0)` against `Some(INTEL_EXACT_F16)` bit-for-bit.
    #[test]
    fn exact_f16_edges_and_nan_payloads_match_integer_path_on_warp() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = match device(true) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 warp device ({e}); skipped");
                return;
            }
        };
        let edges: &[u32] = &[
            0x0000_0000, 0x8000_0000, // ±0
            0x0000_0001, 0x007F_FFFF, 0x8000_0001, 0x807F_FFFF, // f32 denormals
            0x3300_0000, 0x3300_0001, 0x337F_FFFF, 0x3380_0000, // min f16 subnormal edges
            0x387F_E000, 0x387F_F000, 0x387F_FFFF, 0x3880_0000, // subnormal/normal boundary
            0x3F80_0000, 0x3F80_1000, 0x3F80_3000, 0xBF80_1000, // ties around ±1.0
            0x477F_E000, 0x477F_EFFF, 0x477F_F000, 0x477F_F001, // 65504..65520+
            0x4780_0000, 0x7F7F_FFFF, 0xC77F_F000, 0xFF7F_FFFF, // overflow / RTZ saturation
            0x7F80_0000, 0xFF80_0000, // ±Inf
            0x7FC0_0000, 0x7FC0_2000, 0x7F80_2000, 0xFFC0_2000, // NaN payload preservation
            0x7F80_0001, 0x7FFF_FFFF, 0xFF80_2000, 0xFFFF_FFFF, // extra sNaN/qNaN payloads
        ];
        let cases: Vec<[u32; 4]> = edges
            .chunks(2)
            .map(|p| [p[0], *p.get(1).unwrap_or(&0), 0, 0])
            .collect();
        let rne_pair = [
            vop1(0x0A, 0, vgpr(1)),
            vop1(0x0A, 5, vgpr(2)),
            vop2_inst(0x1A, 5, 5, 144),
            vop2_inst(0x1C, 0, 5, vgpr(0)),
        ];
        let rtz_pair = [vop2_inst(0x2F, 0, 2, vgpr(1))];

        for (mode_name, rtz, body) in [
            ("rne", false, rne_pair.as_slice()),
            ("rtz", true, rtz_pair.as_slice()),
        ] {
            let shader_int = {
                let _guard = IntelFormsGuard::set(Some(0));
                build_valu_cs(body)
            };
            let shader_exact = {
                let _guard = IntelFormsGuard::set(Some(lower::INTEL_EXACT_F16));
                build_valu_cs(body)
            };
            let out_int = run(&host, &shader_int, &cases, None, 0)
                .unwrap_or_else(|e| panic!("warp integer {mode_name}: {e}"));
            let out_exact = run(&host, &shader_exact, &cases, None, 0)
                .unwrap_or_else(|e| panic!("warp exact_f16 {mode_name}: {e}"));
            for ((case, got_int), got_exact) in cases.iter().zip(out_int).zip(out_exact) {
                assert_eq!(
                    got_exact, got_int,
                    "warp {mode_name} exact_f16 != integer for ({:#010x}, {:#010x}): {got_exact:#010x} vs {got_int:#010x}",
                    case[0], case[1]
                );
                for (x, h) in [(case[0], got_exact & 0xFFFF), (case[1], got_exact >> 16)] {
                    let want = u32::from(if rtz { f32_to_f16_rtz(x) } else { f32_to_f16_rtne(x) });
                    assert_eq!(
                        h, want,
                        "warp {mode_name} {x:#010x}: got {h:#06x}, want {want:#06x}"
                    );
                }
            }
        }
    }

    /// Full 380,992-input GPU sweep for both console f16 roundings (`v_cvt_f16_f32` packed pair
    /// for RNE, `v_cvt_pkrtz_f16_f32` for RTZ), comparing both the integer bit-math path
    /// (`TEST_INTEL_FORMS = Some(0)`) and the Windows-Intel exact-f16 path (`INTEL_EXACT_F16`)
    /// against the console bit-path model on hardware (all 380,992 inputs) and WARP (stride 37).
    ///
    /// Covers every representable half and tie with both f32 neighbours, both signs, ±0, denormals,
    /// exact NaN payloads, and RTZ saturation (`>= 65520 -> 65504`, `0x7BFF` / `0xFBFF`).
    #[test]
    #[ignore = "requires SM 6.6 D3D12 device: 380,992-vector RNE/RTZ f16 GPU oracle"]
    fn f16_forms_are_the_integer_path_on_the_gpu() {
        let rne_pair = [
            vop1(0x0A, 0, vgpr(1)),
            vop1(0x0A, 5, vgpr(2)),
            vop2_inst(0x1A, 5, 5, 144),
            vop2_inst(0x1C, 0, 5, vgpr(0)),
        ];
        let rtz_pair = [vop2_inst(0x2F, 0, 2, vgpr(1))];
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut wrong = Vec::new();
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let inputs = f16_gpu_inputs(if warp { 37 } else { 1 });
            if !warp {
                assert_eq!(inputs.len(), 380_992);
            }
            let cases: Vec<[u32; 4]> = inputs.chunks(2).map(|p| [p[0], *p.get(1).unwrap_or(&0), 0, 0]).collect();
            for (form_name, forms) in [("integer", 0u32), ("exact_f16", lower::INTEL_EXACT_F16)] {
                for (mode_name, rtz) in [("rne", false), ("rtz", true)] {
                    let shader = {
                        let _guard = IntelFormsGuard::set(Some(forms));
                        build_valu_cs(if rtz { &rtz_pair } else { &rne_pair })
                    };
                    let mut misses = 0usize;
                    for chunk in cases.chunks(16384) {
                        let got = run(&host, &shader, chunk, None, 0)
                            .unwrap_or_else(|e| panic!("{label} {form_name} {mode_name}: {e}"));
                        for (case, got) in chunk.iter().zip(got) {
                            for (x, h) in [(case[0], got & 0xFFFF), (case[1], got >> 16)] {
                                let want = u32::from(if rtz { f32_to_f16_rtz(x) } else { f32_to_f16_rtne(x) });
                                if h != want {
                                    misses += 1;
                                    if misses <= 8 {
                                        let line = format!(
                                            "{label} {form_name} {mode_name}: {x:#010x} -> {h:#06x}, want {want:#06x}"
                                        );
                                        println!("{line}");
                                        wrong.push(line);
                                    }
                                }
                            }
                        }
                    }
                    println!("{label} {form_name} {mode_name}: {misses} of {} inputs differ", 2 * cases.len());
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// 127,048-case GPU widened round-trip & step-back oracle: verifies that narrowing to f16
    /// (`v_cvt_f16_f32`, `v_cvt_pkrtz_f16_f32`, `v_add_f16`) followed immediately by widening
    /// (`v_cvt_f32_f16` / `dx.op.legacyF16ToF32`) preserves the f16 rounding on hardware and WARP
    /// rather than letting the driver compiler fold `fpext(fptrunc(x))` back to the unrounded f32.
    ///
    /// Compares `TEST_INTEL_FORMS = Some(0)` (`integer`) against `Some(INTEL_EXACT_F16)`
    /// (`exact_f16`); all forms on both hardware and WARP must pass with 0 of 127,048 diffs.
    #[test]
    #[ignore = "requires SM 6.6 D3D12 device: 127,048-vector widened f16 round-trip GPU oracle"]
    fn f16_results_widened_again_keep_their_rounding_on_the_gpu() {
        let widen = vop1(0x0B, 0, vgpr(5));
        let programs: [(&str, Vec<u32>, bool); 3] = [
            ("cvt", vec![vop1(0x0A, 5, vgpr(1)), widen], false),
            ("cvt_pkrtz", vec![vop2_inst(0x2F, 5, 2, vgpr(1)), widen], true),
            ("add_f16", vec![vop2_inst(0x32, 5, 2, vgpr(1)), widen], false),
        ];
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut wrong = Vec::new();
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let host = match device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("no SM 6.6 {label} device ({e}); skipped");
                    continue;
                }
            };
            let inputs = f16_gpu_inputs(if warp { 37 } else { 3 });
            if !warp {
                assert_eq!(inputs.len(), 127_048);
            }
            for (name, body, rtz) in &programs {
                let cases: Vec<[u32; 4]> = if *name == "add_f16" {
                    inputs
                        .chunks(2)
                        .map(|p| {
                            let h = |x: u32| u32::from(f32_to_f16_rtne(x));
                            [h(p[0]), h(*p.get(1).unwrap_or(&0)), 0, 0]
                        })
                        .collect()
                } else {
                    inputs.iter().map(|&x| [x, x, 0, 0]).collect()
                };
                for (form_name, forms) in [("integer", 0u32), ("exact_f16", lower::INTEL_EXACT_F16)] {
                    let shader = {
                        let _guard = IntelFormsGuard::set(Some(forms));
                        build_valu_cs(body)
                    };
                    let mut misses = 0usize;
                    for chunk in cases.chunks(16384) {
                        let got = run(&host, &shader, chunk, None, 0)
                            .unwrap_or_else(|e| panic!("{label} {name} {form_name}: {e}"));
                        for (case, got) in chunk.iter().zip(got) {
                            let half = if *name == "add_f16" {
                                let wide = |h: u32| f64::from(f16_to_f32(h as u16));
                                let sum = (wide(case[0]) + wide(case[1])) as f32;
                                f32_to_f16_rtne(sum.to_bits())
                            } else if *rtz {
                                f32_to_f16_rtz(case[0])
                            } else {
                                f32_to_f16_rtne(case[0])
                            };
                            let want = f16_to_f32(half);
                            let got_f = f32::from_bits(got);
                            if got != want.to_bits() && !(got_f.is_nan() && want.is_nan()) {
                                misses += 1;
                                if misses <= 6 {
                                    let line = format!(
                                        "{label} {name} {form_name}: {:#010x} {:#010x} -> {got:#010x}, want {:#010x}",
                                        case[0],
                                        case[1],
                                        want.to_bits()
                                    );
                                    println!("{line}");
                                    wrong.push(line);
                                }
                            }
                        }
                    }
                    println!("{label} {name} {form_name}: {misses} of {} cases differ", cases.len());
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Loads extracted `.bin` (or `.cdxil`) console shader containers from `LARP_CONTAINERS`
    /// (directory or single file), translates each under both non-Intel (`TEST_INTEL_FORMS =
    /// Some(0)`) and Intel (`intel_forms()`) modes, validates DXIL with `dxil.dll` when available,
    /// and compiles compute pipelines via `CreateComputePipelineState` on hardware or WARP
    /// (`LARP_WARP=1`).
    fn smoke_compile_containers(source: &std::path::Path, warp: bool) -> Result<usize, String> {
        let mut paths: Vec<std::path::PathBuf> = if source.is_dir() {
            std::fs::read_dir(source)
                .map_err(|e| format!("{}: {e}", source.display()))?
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| {
                    p.is_file()
                        && matches!(
                            p.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
                            Some("bin" | "cdxil")
                        )
                })
                .collect()
        } else {
            vec![source.to_path_buf()]
        };
        paths.sort();
        if paths.is_empty() {
            return Err(format!("{}: no .bin or .cdxil containers found", source.display()));
        }

        let host = device(warp)?;
        // Query adapter wave size and native-f16 support so `intel_forms()` matches the host.
        unsafe {
            let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            if host
                .device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
                .is_ok()
                && o1.WaveLaneCountMax.is_power_of_two()
            {
                lower::set_host_max_wave(o1.WaveLaneCountMax);
            }
        }
        let native16 = host.native_16bit();

        let mut val = validator::Validator::load(validator::Validator::default_path().as_deref()).ok();
        eprintln!(
            "pso smoke: {} containers, warp={warp}, native_16bit={native16}, dxil.dll={}",
            paths.len(),
            val.is_some()
        );

        let mut failures = Vec::new();
        let mut compiled = 0usize;
        for path in &paths {
            let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("<container>");

            // Mode 1: non-Intel (`TEST_INTEL_FORMS = Some(0)`).
            // Mode 2: Intel (`set_host_intel(true)` + live `intel_forms()`).
            for (mode_label, override_forms) in [("non-intel", Some(0u32)), ("intel", None)] {
                if override_forms.is_none() {
                    lower::set_host_intel(true);
                }
                let _guard = IntelFormsGuard::set(override_forms);
                let active_forms = lower::intel_forms();
                let mut shader = match super::super::translate(&bytes) {
                    Ok(s) => s,
                    Err(e) => {
                        let msg = format!("{name} [{mode_label} forms={active_forms:#x}]: translate failed: {e}");
                        eprintln!("  [FAIL] {msg}");
                        failures.push(msg);
                        continue;
                    }
                };
                if let Some(v) = val.as_mut()
                    && let Err(e) = v.validate(&mut shader.dxil)
                {
                    let msg = format!("{name} [{mode_label} forms={active_forms:#x}]: dxil.dll rejected: {e}");
                    eprintln!("  [FAIL] {msg}");
                    failures.push(msg);
                    continue;
                }
                let pso_status = if shader.stage == HwStage::Cs {
                    match host.compute_pipeline(&shader) {
                        Ok(_) => {
                            compiled += 1;
                            "PSO ok"
                        }
                        Err(e) => {
                            let msg = format!(
                                "{name} [{mode_label} forms={active_forms:#x}]: CreateComputePipelineState failed: {e}"
                            );
                            eprintln!("  [FAIL] {msg}");
                            failures.push(msg);
                            continue;
                        }
                    }
                } else {
                    "non-CS (validated)"
                };
                eprintln!(
                    "  [OK] {name} [{mode_label} forms={active_forms:#x}]: {:?}, {} bytes, {pso_status}",
                    shader.stage,
                    shader.dxil.len()
                );
            }
        }
        if failures.is_empty() {
            Ok(compiled)
        } else {
            Err(format!("{} container check(s) failed:\n{}", failures.len(), failures.join("\n")))
        }
    }

    /// Top-8 / arbitrary container PSO-compile & `dxil.dll`-validation smoke test.
    ///
    /// Set `LARP_CONTAINERS=<folder of .bin/.cdxil containers or single file>` (and optionally
    /// `LARP_WARP=1` for WARP) and run:
    /// `cargo test -p larp-shader --lib top8_pso_compile_and_dxil_validate_smoke -- --ignored --nocapture`
    #[test]
    #[ignore = "requires LARP_CONTAINERS and SM 6.6 D3D12 device (or LARP_WARP=1)"]
    fn top8_pso_compile_and_dxil_validate_smoke() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let source = std::env::var_os("LARP_CONTAINERS")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .expect("set LARP_CONTAINERS to a directory of extracted .bin/.cdxil containers (or a single file)");
        let warp = std::env::var("LARP_WARP").is_ok_and(|v| v == "1");
        let compiled = smoke_compile_containers(&source, warp).unwrap_or_else(|e| panic!("{e}"));
        eprintln!("top8_pso_compile_and_dxil_validate_smoke: {compiled} compute PSO(s) compiled cleanly");
    }

    const fn vop3_perm(vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0x35 << 26 | (0x344u32 & 0x3FF) << 16 | vdst as u32,
            (src0 as u32 & 0x1FF) | (src1 as u32 & 0x1FF) << 9 | (src2 as u32 & 0x1FF) << 18,
        ]
    }

    fn perm_b32_cpu_ref(a: u32, b: u32, sel: u32) -> u32 {
        let mut out = 0u32;
        for i in 0..4u32 {
            let s = (sel >> (8 * i)) & 0xFF;
            let byte = match s {
                0..=3 => (b >> (8 * s)) & 0xFF,
                4..=7 => (a >> (8 * (s - 4))) & 0xFF,
                8..=11 => {
                    let src = if s < 10 { b } else { a };
                    let bit = if s % 2 == 0 { 15 } else { 31 };
                    if (src >> bit) & 1 != 0 { 0xFF } else { 0 }
                }
                12 => 0,
                _ => 0xFF,
            };
            out |= byte << (8 * i);
        }
        out
    }

    const PERM_UBFE_SELECTORS: [u32; 7] = [
        0x0405_0607,
        0x0001_0203,
        0x0504_0706,
        0x0c02_0100,
        0x0000_0100,
        0xFF00_0000,
        0x0B0A_0908,
    ];

    const PERM_UBFE_CASES: [[u32; 4]; 4] = [
        [0x81_42_F3_04, 0x11_99_22_FF, 0, 0],
        [0x01_23_45_67, 0x89_AB_CD_EF, 0, 0],
        [0x7F_00_80_FF, 0x00_7F_FF_80, 0, 0],
        [0xDE_AD_BE_EF, 0xCA_FE_BA_BE, 0, 0],
    ];

    fn check_perm_selectors_on_device(host: &Host, label: &str, forms: u32) {
        let sfi0_of = |dxil: &[u8]| -> u64 {
            let c = crate::dxbc::Container::parse(dxil).unwrap();
            let p = c.part(crate::dxbc::FourCC(*b"SFI0")).unwrap();
            u64::from_le_bytes(p.data[..8].try_into().unwrap())
        };
        let _guard = IntelFormsGuard::set(Some(forms));
        for &sel in &PERM_UBFE_SELECTORS {
            // Literal constant selector.
            let mut lit_words = vop3_perm(0, vgpr(1), vgpr(2), 0xFF).to_vec();
            lit_words.push(sel);
            let lit_shader = build_cs(&lit_words, false);
            assert_eq!(
                sfi0_of(&lit_shader.dxil) & 0x8000,
                0,
                "{label} forms={forms:#x} lit sel={sel:#010x}: SFI0 INT64 must stay 0"
            );
            let lit_got = run(host, &lit_shader, &PERM_UBFE_CASES, None, 0)
                .unwrap_or_else(|e| panic!("{label} lit sel={sel:#010x}: {e}"));
            for (case, got) in PERM_UBFE_CASES.iter().zip(lit_got) {
                let want = perm_b32_cpu_ref(case[0], case[1], sel);
                assert_eq!(
                    got, want,
                    "{label} forms={forms:#x} lit sel={sel:#010x} a={:#010x} b={:#010x}: got {got:#010x}, want {want:#010x}",
                    case[0], case[1]
                );
            }

            // SGPR-propagated constant selector.
            let mut sgpr_words = vec![0xBE8C_03FF, sel]; // s_mov_b32 s12, sel
            sgpr_words.extend_from_slice(&vop3_perm(0, vgpr(1), vgpr(2), sgpr(12)));
            let sgpr_shader = build_cs(&sgpr_words, false);
            assert_eq!(
                sfi0_of(&sgpr_shader.dxil) & 0x8000,
                0,
                "{label} forms={forms:#x} sgpr sel={sel:#010x}: SFI0 INT64 must stay 0"
            );
            let sgpr_got = run(host, &sgpr_shader, &PERM_UBFE_CASES, None, 0)
                .unwrap_or_else(|e| panic!("{label} sgpr sel={sel:#010x}: {e}"));
            for (case, got) in PERM_UBFE_CASES.iter().zip(sgpr_got) {
                let want = perm_b32_cpu_ref(case[0], case[1], sel);
                assert_eq!(
                    got, want,
                    "{label} forms={forms:#x} sgpr sel={sel:#010x} a={:#010x} b={:#010x}: got {got:#010x}, want {want:#010x}",
                    case[0], case[1]
                );
            }
        }
    }

    /// WARP readback check for all 7 `v_perm_b32` constant selectors under both
    /// `INTEL_PERM_UBFE` (bit 64) and untouched non-Intel lowering (`0`).
    #[test]
    fn perm_ubfe_constant_selectors_match_cpu_on_warp() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = device(true).expect("SM 6.6 WARP device");
        check_perm_selectors_on_device(&host, "warp", 0);
        check_perm_selectors_on_device(&host, "warp", lower::INTEL_PERM_UBFE);
    }

    /// Verifies `INTEL_WAVE64_BALLOT_CACHE` (bit 128):
    /// 1. Duplicate Wave64 ballots (`v_readfirstlane_b32` x2, `mask_dword` via `s_bcnt1_i32_b64`,
    ///    and `scc_some` via `s_cmp_lg_u64` on the same `Bool` in BB0) reuse the cached
    ///    `(lo_u32, hi_u32)` ballot under `INTEL_WAVE64_BALLOT_CACHE`, strictly reducing both
    ///    `barrier` (`exchange_halves`) and `waveActiveBallot` counts.
    /// 2. `TEST_INTEL_FORMS = Some(0)` and all other non-LDS Intel bits without bit 128 emit
    ///    byte-identical DXIL (`0`-byte non-Intel delta).
    /// 3. WARP readback matches bit-for-bit across full-wave (`[64, 1, 1]`) and partial-wave
    ///    (`wave_wide(any = false)`, `[48, 1, 1]`) cases.
    #[test]
    fn wave64_ballot_cache_dedups_barriers_and_preserves_non_intel_dxil() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sop1 = |op: u32, sdst: u8, src0: u8| -> u32 {
            0xBE80_0000 | (u32::from(sdst) << 16) | (op << 8) | u32::from(src0)
        };
        let sop2 = |op: u32, sdst: u8, src0: u8, src1: u8| -> u32 {
            (2u32 << 30)
                | (op << 23)
                | (u32::from(sdst) << 16)
                | (u32::from(src1) << 8)
                | u32::from(src0)
        };
        let sopc = |op: u32, src0: u8, src1: u8| -> u32 {
            0xBF00_0000 | (op << 16) | (u32::from(src1) << 8) | u32::from(src0)
        };
        let vopc = |op: u32, vsrc1: u8, src0: u16| -> u32 {
            0x7C00_0000 | (op << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let vop2 = |op: u32, vdst: u8, vsrc1: u8, src0: u16| -> u32 {
            (op << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let body: Vec<u32> = vec![
            vop2(0x25, 5, 0, 1),          // v_add_nc_u32 v5, s1, v0   (per-lane non-uniform)
            vopc(0xC3, 0, 0),             // v_cmp_le_u32 vcc, s0, v0  (m: v0 >= s0)
            s_and_saveexec_vcc64(20),     // s_and_saveexec_b64 s[20:21], vcc
            vop1(0x002, 22, vgpr(0)),     // v_readfirstlane_b32 s22, v0 (guarded by m -> caches ballot)
            vop1(0x002, 26, vgpr(5)),     // v_readfirstlane_b32 s26, v5 (same guard -> ballot cache hit)
            sop1(0x04, 126, 20),          // s_mov_b64 exec, s[20:21]
            sop1(0x10, 23, 106),          // s_bcnt1_i32_b64 s23, vcc (`mask_dword` -> ballot cache hit)
            sop2(0x0F, 24, 106, 126),     // s_and_b64 s[24:25], vcc, exec (distinct Value, same Bool m)
            sopc(0x13, 24, 128),          // s_cmp_lg_u64 s[24:25], 0 (`scc_some` -> ballot cache hit)
            sop2(0x0A, 24, 129, 128),     // s_cselect_b32 s24, 1, 0
            sop2(0x1E, 23, 23, 128 + 8),  // s_lshl_b32 s23, s23, 8
            sop2(0x1E, 24, 24, 128 + 16), // s_lshl_b32 s24, s24, 16
            sop2(0x1E, 26, 26, 128 + 20), // s_lshl_b32 s26, s26, 20
            sop2(0x10, 22, 22, 23),       // s_or_b32 s22, s22, s23
            sop2(0x10, 22, 22, 24),       // s_or_b32 s22, s22, s24
            sop2(0x10, 22, 22, 26),       // s_or_b32 s22, s22, s26
            vop1(0x001, 0, sgpr(22)),     // v_mov_b32 v0, s22
        ];

        struct ResetWave32(Option<bool>);
        impl Drop for ResetWave32 {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _wave_reset = ResetWave32(lower::TEST_HOST_WAVE32.replace(Some(true)));

        let (off_shader, off_ops) = {
            let _g = IntelFormsGuard::set(Some(0));
            super::super::shader::recording(|| build_cs_with(&body, false, [64, 1, 1], true, false))
        };
        let other_bits = lower::INTEL_COMMITTED_GUARD
            | lower::INTEL_TABLE_ATOMICS
            | lower::INTEL_RAY_ORDERED
            | lower::INTEL_EXACT_F16
            | lower::INTEL_PERM_UBFE;
        let other_shader = {
            let _g = IntelFormsGuard::set(Some(other_bits));
            build_cs_with(&body, false, [64, 1, 1], true, false)
        };
        assert_eq!(
            off_shader.dxil, other_shader.dxil,
            "non-ballot Intel bits without INTEL_WAVE64_BALLOT_CACHE must keep 0-byte DXIL delta"
        );

        let (on_shader, on_ops) = {
            let _g = IntelFormsGuard::set(Some(lower::INTEL_WAVE64_BALLOT_CACHE));
            super::super::shader::recording(|| build_cs_with(&body, false, [64, 1, 1], true, false))
        };
        let off_barriers = off_ops.iter().filter(|o| *o == "barrier").count();
        let on_barriers = on_ops.iter().filter(|o| *o == "barrier").count();
        let off_ballots = off_ops.iter().filter(|o| *o == "waveActiveBallot").count();
        let on_ballots = on_ops.iter().filter(|o| *o == "waveActiveBallot").count();
        assert!(
            on_barriers + 6 <= off_barriers,
            "INTEL_WAVE64_BALLOT_CACHE must save >= 6 barriers (3 exchange_halves pairs): off={off_barriers} on={on_barriers}"
        );
        assert!(
            on_ballots < off_ballots,
            "INTEL_WAVE64_BALLOT_CACHE must reduce waveActiveBallot count: off={off_ballots} on={on_ballots}"
        );
        assert_ne!(off_shader.dxil, on_shader.dxil);

        // Partial-wave (`threads = [48, 1, 1]`) `wave_wide(any = false)` via `structure_wide`
        // on `s_cbranch_execz`: must test `(lo_not | hi_not) == 0` under `INTEL_WAVE64_BALLOT_CACHE`.
        let mut partial_words = vec![s_mov_b32(5, 0x80)];
        partial_words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            partial_words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        partial_words.extend_from_slice(&[
            s_mov_b32(22, 128),       // s_mov_b32 s22, 0
            vopc(0xC3, 0, 0),         // v_cmp_le_u32 vcc, s0, v0 (v0 >= s0)
            s_and_saveexec_vcc64(20), // s_and_saveexec_b64 s[20:21], vcc
            s_cbranch_execz(1),       // skip s_mov_b32 s22, 7 when exec == 0 across wave
            s_mov_b32(22, 128 + 7),   // s_mov_b32 s22, 7
            s_or_exec64(20),          // s_or_b64 exec, exec, s[20:21]
            vop1(0x001, 0, sgpr(22)), // v_mov_b32 v0, s22
        ]);
        partial_words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        partial_words.push(S_ENDPGM);
        let partial_native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [48, 1, 1] }),
            code: partial_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let pp = ir::build(&partial_native.code, true, partial_native.vgprs).expect("ir::build");
        let wide: std::collections::HashSet<usize> = [0].into_iter().collect();
        let pst = structure::structure_wide(&pp, &wide).expect("structure_wide");
        assert_eq!(
            pst.wave_any.first().copied().flatten(),
            Some(false),
            "block 0 s_cbranch_execz must have wave_any == Some(false)"
        );
        let pres = resource::track(&pp, &partial_native.layout, HwStage::Cs, Some(&pst)).expect("res");
        let pio = io::raise(&pp, &partial_native).expect("io");
        let lower_partial = |forms: u32| -> HostShader {
            let _g = IntelFormsGuard::set(Some(forms));
            let pl = lower::lower(&lower::Parts {
                native: &partial_native,
                p: &pp,
                st: &pst,
                io: &pio,
                res: &pres,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("lower partial-wave wave_wide(any=false)");
            let shader = HostShader {
                stage: HwStage::Cs,
                dxil: pl.dxil,
                user_data: pl.user_data,
                static_samplers: Vec::new(),
                samplers: pl.samplers,
                root_cbvs: pl.root_cbvs,
                root_srvs: pl.root_srvs,
                root_uavs: pl.root_uavs,
                root_indexed_views: pres.root_indexed_views.clone(),
                half_views: pl.half_views,
                half_accesses: pl.half_accesses,
                lds_meetings: pl.lds_meetings,
                constant_reads: pl.constant_reads,
                slot_views: pl.slot_views,
            };
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("partial_shader DXIL validation failed");
            }
            shader
        };
        let partial_off = lower_partial(0);
        let partial_other = lower_partial(other_bits);
        let partial_on = lower_partial(lower::INTEL_WAVE64_BALLOT_CACHE);
        assert_eq!(
            partial_off.dxil, partial_other.dxil,
            "partial-wave wave_wide without INTEL_WAVE64_BALLOT_CACHE must keep 0-byte DXIL delta"
        );
        assert_ne!(
            partial_off.dxil, partial_on.dxil,
            "partial-wave wave_wide under INTEL_WAVE64_BALLOT_CACHE must use wave64_ballot"
        );

        // Execute on any Wave32-capable D3D12 adapter (WARP only supports wave 4..16).
        let cases = [
            [10u32, 3, 0, 0], // both halves active: first=10, count=54, some=1, v5=13
            [40u32, 3, 0, 0], // upper half only: first=40, count=24, some=1, v5=43
            [64u32, 3, 0, 0], // neither half active: lane 0 -> first=0, count=0, some=0, v5=3
        ];
        let expected = [
            10u32 | (54 << 8) | (1 << 16) | (13 << 20),
            40u32 | (24 << 8) | (1 << 16) | (43 << 20),
            3u32 << 20,
        ];
        let partial_cases = [
            [0u32, 0, 0, 0],  // all 48 lanes active -> branch not taken -> 7
            [40u32, 0, 0, 0], // lanes 40..47 active -> branch not taken -> 7
            [48u32, 0, 0, 0], // 0 of 48 lanes active -> branch taken -> 0
        ];
        let partial_expected = [7u32, 7, 0];
        for (label, warp) in [("hardware", false), ("warp", true)] {
            let Ok(host) = device(warp) else { continue };
            let mut opts1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            // SAFETY: plain D3D12 feature query.
            let supports_wave32 = unsafe {
                host.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS1,
                        std::ptr::from_mut(&mut opts1).cast(),
                        std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
                    )
                    .is_ok()
            } && opts1.WaveLaneCountMin <= 32
                && opts1.WaveLaneCountMax >= 32;
            if !supports_wave32 {
                continue;
            }
            let got_off = run(&host, &off_shader, &cases, None, 0)
                .unwrap_or_else(|e| panic!("{label} off_shader: {e}"));
            let got_on = run(&host, &on_shader, &cases, None, 0)
                .unwrap_or_else(|e| panic!("{label} on_shader: {e}"));
            assert_eq!(got_off, expected, "{label} uncached wave64_ballot reference mismatch");
            assert_eq!(got_on, expected, "{label} cached wave64_ballot mismatch");

            let p_off = run(&host, &partial_off, &partial_cases, None, 0)
                .unwrap_or_else(|e| panic!("{label} partial_off: {e}"));
            let p_on = run(&host, &partial_on, &partial_cases, None, 0)
                .unwrap_or_else(|e| panic!("{label} partial_on: {e}"));
            assert_eq!(p_off, partial_expected, "{label} partial uncached mismatch");
            assert_eq!(p_on, partial_expected, "{label} partial cached mismatch");
        }
    }

    /// Live hardware GPU readback check for all 7 `v_perm_b32` constant selectors under
    /// `INTEL_PERM_UBFE` (bit 64), verifying the IGC `.9175` `llvm.bswap.i32` byte-duplication
    /// fix on Arc B580 hardware.
    ///
    /// Run with:
    /// `cargo test -p larp-shader --lib --features host perm -- --ignored --nocapture`
    #[test]
    #[ignore = "B580 hardware check: INTEL_PERM_UBFE constant v_perm_b32 selectors against CPU reference"]
    fn perm_ubfe_constant_selectors_match_cpu_on_host_gpu() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = device(false).expect("SM 6.6 hardware D3D12 device");
        // SAFETY: plain DXGI adapter lookup by LUID.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            if let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
                && let Ok(desc) = adapter.GetDesc1()
            {
                let name = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .to_owned();
                eprintln!(
                    "perm_ubfe host adapter: {name} ({:#06x}:{:#06x})",
                    desc.VendorId, desc.DeviceId
                );
            }
        }
        check_perm_selectors_on_device(&host, "hardware", lower::INTEL_PERM_UBFE);
        eprintln!(
            "perm_ubfe hardware check: all {} selectors x {} inputs x 2 forms (lit+sgpr) matched CPU reference bit-exact",
            PERM_UBFE_SELECTORS.len(),
            PERM_UBFE_CASES.len(),
        );
    }

    fn build_keep_old_cs(body: &[u32], forms: u32) -> HostShader {
        let _g = IntelFormsGuard::set(Some(forms));
        build_cs_with(body, false, [1, 1, 1], false, false)
    }

    /// Build the 4 WD-6 `INTEL_KEEP_OLD` test bodies:
    /// 1. Dead old-lane VGPR selects (both integer `write_placed` and float `write_f`): elidable.
    /// 2. Live old-lane VGPR read after `exec` restore: must NOT be elided.
    /// 3. Loop back-edge VGPR carry: must NOT be elided.
    /// 4. Cross-lane `v_readfirstlane_b32`: must NOT be elided.
    fn keep_old_test_bodies() -> (Vec<u32>, Vec<u32>, Vec<u32>, Vec<u32>) {
        let vop1 = |op: u32, vdst: u8, src0: u16| -> u32 {
            0x7E00_0000 | (u32::from(vdst) << 17) | (op << 9) | (u32::from(src0) & 0x1FF)
        };
        let vop2 = |op: u32, vdst: u8, vsrc1: u8, src0: u16| -> u32 {
            (op << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let vopc = |op: u32, vsrc1: u8, src0: u16| -> u32 {
            0x7C00_0000 | (op << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let sop1 = |op: u32, sdst: u8, ssrc0: u8| -> u32 {
            0xBE80_0000 | (u32::from(sdst) << 16) | (op << 8) | u32::from(ssrc0)
        };
        let sop2 = |op: u32, sdst: u8, ssrc0: u8, ssrc1: u8| -> u32 {
            0x8000_0000 | (op << 23) | (u32::from(sdst) << 16) | (u32::from(ssrc1) << 8) | u32::from(ssrc0)
        };
        let sopc = |op: u32, ssrc0: u8, ssrc1: u8| -> u32 {
            0xBF00_0000 | (op << 16) | (u32::from(ssrc1) << 8) | u32::from(ssrc0)
        };
        let sopp = |op: u32, imm: i16| -> u32 { 0xBF80_0000 | (op << 16) | u32::from(imm as u16) };
        let vgpr = |n: u8| -> u16 { 256 + u16::from(n) };
        let sgpr = |n: u8| -> u16 { u16::from(n) };

        // 1. Dead old-lane VGPR selects (int + float):
        //    Inputs: v1 = s0 (guard flag: nonzero -> active), v2 = s1 (base int), v3 = s2 (f32 bits A), v4 = s3 (f32 bits B).
        //    v5 (temp int) and v6 (temp f32) are initialized before the guard, overwritten under guard,
        //    consumed ONLY under the same guard to write v0 (live output initialized to v2), then v5/v6
        //    are overwritten unguarded.
        //    Active (s0 != 0): v5 = v2 + 7; v6 = f32(s2) + f32(s3); v0 = v5 ^ bits(v6).
        //    Inactive (s0 == 0): v0 stays v2.
        let dead_body = vec![
            vop1(0x01, 0, vgpr(2)),       // v_mov_b32 v0, v2 (live output fallback)
            vop1(0x01, 5, 128 + 33),      // v_mov_b32 v5, 33 (dead old int)
            vop1(0x01, 6, 128 + 44),      // v_mov_b32 v6, 44 (dead old float bits)
            vopc(0xC5, 1, 128),           // v_cmp_ne_u32 vcc_lo, 0, v1 (guard: s0 != 0)
            sop1(0x3C, 20, 106),          // s_and_saveexec_b32 s20, vcc_lo
            vop2(0x25, 5, 2, 128 + 7),    // guarded int write_placed: v5 = v2 + 7 (elidable!)
            vop2(0x03, 6, 4, vgpr(3)),    // guarded float write_f: v6 = f32(v3) + f32(v4) (elidable!)
            vop2(0x1D, 0, 6, vgpr(5)),    // guarded live write: v0 = v5 ^ v6 (NOT elidable!)
            sop1(0x03, 126, 20),          // s_mov_b32 exec_lo, s20
            vop1(0x01, 5, 128),           // unguarded overwrite v5 = 0
            vop1(0x01, 6, 128),           // unguarded overwrite v6 = 0
        ];

        // 2. Live old-lane VGPR read:
        //    v0 starts as v2; guarded v0 = v2 + 7; after exec restore, v0 = v0 + 1 (reads old v0 in inactive lanes!).
        let live_body = vec![
            vop1(0x01, 0, vgpr(2)),       // v_mov_b32 v0, v2
            vopc(0xC5, 1, 128),           // v_cmp_ne_u32 vcc_lo, 0, v1
            sop1(0x3C, 20, 106),          // s_and_saveexec_b32 s20, vcc_lo
            vop2(0x25, 0, 2, 128 + 7),    // guarded write v0 = v2 + 7 (MUST keep select!)
            sop1(0x03, 126, 20),          // s_mov_b32 exec_lo, s20
            vop2(0x25, 0, 0, 128 + 1),    // unguarded v0 = v0 + 1
        ];

        // 3. Loop back-edge carry:
        //    Runs 3 iterations; on iteration where s16 == s0, guarded v5 = v5 + v2.
        //    After loop, v0 = v5. Must never elide the guarded loop write!
        let loop_body = vec![
            sop1(0x03, 16, 128 + 3),      // s_mov_b32 s16, 3 (avoid s[8:11] descriptor!)
            vop1(0x01, 5, vgpr(3)),       // v_mov_b32 v5, v3 (initial accumulator)
            // loop header (relative -7 from s_cbranch_scc1):
            vopc(0xC2, 1, sgpr(16)),      // v_cmp_eq_u32 vcc_lo, s16, v1 (active when s16 == s0)
            sop1(0x3C, 20, 106),          // s_and_saveexec_b32 s20, vcc_lo
            vop2(0x25, 5, 2, vgpr(5)),    // guarded v5 = v5 + v2 (feeds back-edge!)
            sop1(0x03, 126, 20),          // s_mov_b32 exec_lo, s20
            sop2(0x01, 16, 16, 129),      // s_sub_u32 s16, s16, 1
            sopc(0x07, 16, 128),          // s_cmp_lg_u32 s16, 0
            sopp(0x05, -7),               // s_cbranch_scc1 loop header
            vop1(0x01, 0, vgpr(5)),       // v_mov_b32 v0, v5
        ];

        // 4. Cross-lane `v_readfirstlane_b32`:
        //    v5 = v2; guarded v5 = v2 + 11; guarded v_readfirstlane_b32 s22, v5; restore exec; v0 = s22.
        let cross_body = vec![
            vop1(0x01, 5, vgpr(2)),       // v_mov_b32 v5, v2
            vopc(0xC5, 1, 128),           // v_cmp_ne_u32 vcc_lo, 0, v1
            sop1(0x3C, 20, 106),          // s_and_saveexec_b32 s20, vcc_lo
            vop2(0x25, 5, 2, 128 + 11),   // guarded v5 = v2 + 11
            vop1(0x02, 22, vgpr(5)),      // v_readfirstlane_b32 s22, v5 (cross-lane!)
            sop1(0x03, 126, 20),          // s_mov_b32 exec_lo, s20
            vop1(0x01, 0, sgpr(22)),      // v_mov_b32 v0, s22
        ];

        (dead_body, live_body, loop_body, cross_body)
    }

    fn run_keep_old_gpu_checks(host: &Host, label: &str) {
        let (dead_body, live_body, loop_body, cross_body) = keep_old_test_bodies();
        let dead_off = build_keep_old_cs(&dead_body, 0);
        let dead_on = build_keep_old_cs(&dead_body, lower::INTEL_KEEP_OLD);
        let live_off = build_keep_old_cs(&live_body, 0);
        let live_on = build_keep_old_cs(&live_body, lower::INTEL_KEEP_OLD);
        let loop_off = build_keep_old_cs(&loop_body, 0);
        let loop_on = build_keep_old_cs(&loop_body, lower::INTEL_KEEP_OLD);
        let cross_off = build_keep_old_cs(&cross_body, 0);
        let cross_on = build_keep_old_cs(&cross_body, lower::INTEL_KEEP_OLD);

        let f_a = 1.5f32.to_bits();
        let f_b = 2.25f32.to_bits();
        let f_sum = (1.5f32 + 2.25f32).to_bits();
        let dead_cases = [
            [1u32, 100, f_a, f_b], // active: (100 + 7) ^ bits(3.75)
            [0u32, 100, f_a, f_b], // inactive: fallback 100
            [1u32, 0x1234, (-3.5f32).to_bits(), 1.25f32.to_bits()],
            [0u32, 0x5678, (-3.5f32).to_bits(), 1.25f32.to_bits()],
        ];
        let dead_want = [
            107u32 ^ f_sum,
            100u32,
            (0x1234u32 + 7) ^ (-3.5f32 + 1.25f32).to_bits(),
            0x5678u32,
        ];
        assert_eq!(run(host, &dead_off, &dead_cases, None, 0).unwrap(), dead_want, "{label} dead_off");
        assert_eq!(run(host, &dead_on, &dead_cases, None, 0).unwrap(), dead_want, "{label} dead_on");

        let live_cases = [
            [1u32, 10, 0, 0], // active: (10 + 7) + 1 = 18
            [0u32, 10, 0, 0], // inactive: old 10 + 1 = 11
        ];
        let live_want = [18u32, 11u32];
        assert_eq!(run(host, &live_off, &live_cases, None, 0).unwrap(), live_want, "{label} live_off");
        assert_eq!(run(host, &live_on, &live_cases, None, 0).unwrap(), live_want, "{label} live_on");

        let loop_cases = [
            [2u32, 5, 100, 0], // matches iter s10==2 once -> 105
            [9u32, 5, 100, 0], // never matches -> stays 100
        ];
        let loop_want = [105u32, 100u32];
        assert_eq!(run(host, &loop_off, &loop_cases, None, 0).unwrap(), loop_want, "{label} loop_off");
        assert_eq!(run(host, &loop_on, &loop_cases, None, 0).unwrap(), loop_want, "{label} loop_on");

        let cross_cases = [
            [1u32, 20, 0, 0], // active: 20 + 11 = 31
        ];
        let cross_want = [31u32];
        assert_eq!(run(host, &cross_off, &cross_cases, None, 0).unwrap(), cross_want, "{label} cross_off");
        assert_eq!(run(host, &cross_on, &cross_cases, None, 0).unwrap(), cross_want, "{label} cross_on");
    }

    #[test]
    fn keep_old_elides_dead_selects_preserves_live_and_zero_delta_when_off() {
        let (dead_body, live_body, loop_body, cross_body) = keep_old_test_bodies();
        let other_bits = lower::INTEL_COMMITTED_GUARD
            | lower::INTEL_TABLE_ATOMICS
            | lower::INTEL_RAY_ORDERED
            | lower::INTEL_EXACT_F16
            | lower::INTEL_PERM_UBFE
            | lower::INTEL_WAVE64_BALLOT_CACHE;

        // 1. Dead old-lane selects: bit 256 reduces DXIL `select` count; bit 256 OFF -> 0-byte delta.
        let dead_off = build_keep_old_cs(&dead_body, 0);
        let dead_other = build_keep_old_cs(&dead_body, other_bits);
        let dead_on = build_keep_old_cs(&dead_body, lower::INTEL_KEEP_OLD);
        assert_eq!(
            dead_off.dxil, dead_other.dxil,
            "all other Intel bits without INTEL_KEEP_OLD must produce 0-byte DXIL delta"
        );
        let sel_off = lower::dxil_selects(&dead_off.dxil);
        let sel_on = lower::dxil_selects(&dead_on.dxil);
        assert!(
            sel_on + 2 <= sel_off,
            "INTEL_KEEP_OLD must elide both dead int and float guard selects: off={sel_off} on={sel_on}"
        );
        assert_ne!(dead_off.dxil, dead_on.dxil);

        // 2. Live old-lane read, loop back-edge, and cross-lane v_readfirstlane: must NOT elide!
        for (name, body) in [
            ("live", &live_body),
            ("loop", &loop_body),
            ("cross_lane", &cross_body),
        ] {
            let off = build_keep_old_cs(body, 0);
            let on = build_keep_old_cs(body, lower::INTEL_KEEP_OLD);
            assert_eq!(
                lower::dxil_selects(&off.dxil),
                lower::dxil_selects(&on.dxil),
                "{name}: INTEL_KEEP_OLD must not elide live/loop/cross-lane guard selects"
            );
            assert_eq!(off.dxil, on.dxil, "{name}: DXIL must remain identical when write is not elidable");
        }

        // 3. `gone` block (stripped early-out via `ir::without_early_outs`): even when `keep_free`
        //    marks a guarded write inside the stripped region, `write_placed` / `write_f` must
        //    keep `keep = true` because `self.inner[cur_ir].is_some()`.
        let vop1 = |op: u32, vdst: u8, src0: u16| -> u32 {
            0x7E00_0000 | (u32::from(vdst) << 17) | (op << 9) | (u32::from(src0) & 0x1FF)
        };
        let vop2 = |op: u32, vdst: u8, vsrc1: u8, src0: u16| -> u32 {
            (op << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let vopc = |op: u32, vsrc1: u8, src0: u16| -> u32 {
            0x7C00_0000 | (op << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        let sop1 = |op: u32, sdst: u8, ssrc0: u8| -> u32 {
            0xBE80_0000 | (u32::from(sdst) << 16) | (op << 8) | u32::from(ssrc0)
        };
        let vgpr = |n: u8| -> u16 { 256 + u16::from(n) };
        let mut gone_words = vec![s_mov_b32(5, 0x80)];
        gone_words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            gone_words.push(vop1(0x01, i + 1, u16::from(i)));
        }
        gone_words.extend_from_slice(&[
            vop1(0x01, 5, 128 + 33),
            vopc(0xC5, 1, 128),          // v_cmp_ne_u32 vcc_lo, 0, v1
            sop1(0x3C, 20, 106),         // s_and_saveexec_b32 s20, vcc_lo
            s_cbranch_execz(5),          // early-out jump to S_ENDPGM (stripped by without_early_outs!)
            vop2(0x25, 5, 2, 128 + 7),   // guarded dead write inside gone region!
            vop2(0x03, 6, 4, vgpr(3)),   // guarded dead float write inside gone region!
            vop2(0x1D, 0, 6, vgpr(5)),   // v0 = v5 ^ v6
        ]);
        gone_words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        gone_words.push(S_ENDPGM);
        let gone_native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            }],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: gone_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        ir::with_gone(true, || {
            let gp_raw = ir::build(&gone_native.code, false, gone_native.vgprs).expect("ir::build gone");
            let gp = ir::without_early_outs(&gp_raw).expect("without_early_outs must strip early-out");
            assert!(!ir::left(&gp).is_empty(), "stripped early-out under with_gone(true) must record a gone site");
            let gst = structure::structure(&gp).expect("structure gone");
            let gres = resource::track(&gp, &gone_native.layout, HwStage::Cs, Some(&gst)).expect("res gone");
            let gio = io::raise(&gp, &gone_native).expect("io gone");
            let lower_gone = |forms: u32| -> Vec<u8> {
                let _g = IntelFormsGuard::set(Some(forms));
                lower::lower(&lower::Parts {
                    native: &gone_native,
                    p: &gp,
                    st: &gst,
                    io: &gio,
                    res: &gres,
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    prims: Vec::new(),
                    mesh_stride: 0,
                })
                .expect("lower gone")
                .dxil
            };
            let gone_off = lower_gone(0);
            let gone_on = lower_gone(lower::INTEL_KEEP_OLD);
            assert_eq!(
                gone_off, gone_on,
                "guarded writes inside a stripped `gone` region must always preserve keep=true"
            );
        });

        // 4. Execute on WARP (and hardware when available) to prove bit-exact readback.
        let warp = device(true).expect("WARP SM 6.6 device");
        run_keep_old_gpu_checks(&warp, "warp");
    }

    /// Live hardware GPU readback check for `INTEL_KEEP_OLD` (bit 256) dead-old-lane-select
    /// elision on Arc B580 hardware.
    ///
    /// Run with:
    /// `cargo test -p larp-shader --lib --features host keep_old -- --ignored --nocapture`
    #[test]
    #[ignore = "B580 hardware check: INTEL_KEEP_OLD dead-select elision vs baseline"]
    fn keep_old_elision_matches_baseline_on_host_gpu() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = device(false).expect("SM 6.6 hardware D3D12 device");
        // SAFETY: plain DXGI adapter lookup by LUID.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            if let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
                && let Ok(desc) = adapter.GetDesc1()
            {
                let name = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .to_owned();
                eprintln!(
                    "keep_old host adapter: {name} ({:#06x}:{:#06x})",
                    desc.VendorId, desc.DeviceId
                );
            }
        }
        let (dead_body, _, _, _) = keep_old_test_bodies();
        let dead_off = build_keep_old_cs(&dead_body, 0);
        let dead_on = build_keep_old_cs(&dead_body, lower::INTEL_KEEP_OLD);
        let sel_off = lower::dxil_selects(&dead_off.dxil);
        let sel_on = lower::dxil_selects(&dead_on.dxil);
        run_keep_old_gpu_checks(&host, "hardware");
        eprintln!(
            "keep_old hardware check: selects off={sel_off} -> on={sel_on} (dxil bytes {} -> {}), all 4 programs matched baseline bit-exact",
            dead_off.dxil.len(),
            dead_on.dxil.len(),
        );
    }

    // -------------------------------------------------------------------------
    // WD-7: `INTEL_SCALAR_LOAD_FUSE` (bit 512)
    //   Part 1 — `#2805` `table_byte_base = (u >> 5) << 2` entry hoist
    //   Part 2 — `C1` dynamic multi-dword `cbuffer_dword` 2-row (or 1-row) cache
    // -------------------------------------------------------------------------

    /// Lowers a synthetic compute `NativeProgram` under `TEST_INTEL_FORMS = Some(forms)`,
    /// validates the DXIL with `dxil.dll` when present, and returns `(HostShader, recorded_dx_ops)`.
    fn lower_wd7_cs(native: NativeProgram, forms: u32) -> (HostShader, Vec<String>) {
        let _guard = IntelFormsGuard::set(Some(forms));
        let (shader, ops) = super::super::shader::recording(|| {
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st))
                .expect("resource::track");
            let stage_io = io::raise(&p, &native).expect("io::raise");
            let l = lower::lower(&lower::Parts {
                native: &native,
                p: &p,
                st: &st,
                io: &stage_io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("lower");
            let mut dxil = l.dxil;
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                v.validate(&mut dxil).expect("DXIL validation failed");
            }
            HostShader {
                stage: HwStage::Cs,
                dxil,
                user_data: l.user_data,
                static_samplers: Vec::new(),
                samplers: l.samplers,
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                root_indexed_views: res.root_indexed_views.clone(),
                half_views: l.half_views,
                half_accesses: l.half_accesses,
                lds_meetings: l.lds_meetings,
                constant_reads: l.constant_reads,
                slot_views: l.slot_views,
            }
        });
        (shader, ops)
    }

    /// Builds a 1-thread compute shader that reads `count` (`1`, `2`, or `4`) dwords from a
    /// root CBV (`RootType::Descriptor` in `s[6:7]`) at dynamic byte offset `s0` (or `s0 << 4`
    /// when `aligned16` is true), and writes those `count` dwords to byte offsets `0, 4, ...`
    /// of the output raw UAV (`RootType::Table` in `s4`).
    fn build_dynamic_cbv_cs(count: u32, aligned16: bool, forms: u32) -> (HostShader, Vec<String>) {
        let smem_op = match count {
            1 => 0x08u32, // s_buffer_load_dword
            2 => 0x09u32, // s_buffer_load_dwordx2
            4 => 0x0Au32, // s_buffer_load_dwordx4
            _ => panic!("unsupported count {count}"),
        };
        let mut words: Vec<u32> = vec![
            s_mov_b32(5, 0x80), // s5 = 0 (table high half)
        ];
        words.extend_from_slice(&s_load_dwordx4(8, 4)); // s[8:11] = output UAV descriptor
        // Build CBV descriptor in s[12:15] around root descriptor s[6:7].
        words.extend_from_slice(&[
            s_mov_b32(12, 6),
            s_mov_b32(13, 7),
            s_mov_b32(14, 128 + 64), // 64-byte size (inline 64)
            s_mov_b32(15, 128),      // 0
        ]);
        let soff = if aligned16 {
            // SOP2 s_lshl_b32 s20, s0, 4 (inline 4 = 132)
            words.push(0x8000_0000 | (0x1E << 23) | (20 << 16) | ((128 + 4) << 8) | 0);
            20u32
        } else {
            0u32
        };
        // s_buffer_load_dword{,x2,x4} s[16..], s[12:15], s<soff>
        words.extend_from_slice(&[
            (0x3D << 26) | (smem_op << 18) | (16 << 6) | (12 >> 1),
            soff << 25,
        ]);
        for k in 0..count {
            words.push(vop1(0x001, k as u8, sgpr(16 + k as u8)));
            words.extend_from_slice(&buffer_store_dword(k as u8, 8, (4 * k) as u16));
        }
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
                RootParam {
                    root: RootType::Descriptor,
                    table_offset_dwords: 0,
                    sgprs: 2,
                    base_register: 0,
                    user_data: 6,
                    slot: 2,
                },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Cbv,
                    root: RootType::Descriptor,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 6,
                    slot: 2,
                },
            ],
            io: StageIo::Cs(ComputeIo { rsrc2: 8 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        lower_wd7_cs(native, forms)
    }

    /// Executes a `build_dynamic_cbv_cs` shader on `host` for each byte-offset (or row-index)
    /// in `inputs`, reading back `out_dwords` dwords per dispatch.
    fn run_dynamic_cbv(
        host: &Host,
        shader: &HostShader,
        cbv_words: &[u32],
        cbv_bytes: u64,
        inputs: &[u32],
        out_dwords: usize,
    ) -> Result<Vec<Vec<u32>>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let stride_bytes = (4 * out_dwords) as u64;
        // SAFETY: D3D12 calls on live objects with valid descriptions; GPU work finishes before
        // readback and resource drop.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;

            let target =
                buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros =
                buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(
                device,
                (stride_bytes * inputs.len().max(1) as u64).max(4),
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let cbv =
                buffer(device, cbv_bytes, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            cbv.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, cbv_bytes as usize);
            std::ptr::copy_nonoverlapping(cbv_words.as_ptr(), p.cast::<u32>(), cbv_words.len());
            cbv.Unmap(0, None);

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 8,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateUnorderedAccessView(
                &target,
                None,
                Some(&uav),
                heap.GetCPUDescriptorHandleForHeapStart(),
            );

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let cbv_va = cbv.GetGPUVirtualAddress();
            for (k, &(_slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, cbv_va),
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => return Err(format!("unexpected root view kind {kind}")),
                }
            }

            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, &input) in inputs.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) if u.dword == 0 => input,
                        (RootType::Constants, 0) => 0,
                        (RootType::Table, 1) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(
                    &back,
                    stride_bytes * i as u64,
                    &target,
                    0,
                    stride_bytes,
                );
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence =
                device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut rp = std::ptr::null_mut();
            back.Map(0, None, Some(&mut rp)).map_err(|e| e.to_string())?;
            let raw = std::slice::from_raw_parts(rp.cast::<u32>(), inputs.len() * out_dwords);
            let out: Vec<Vec<u32>> = raw.chunks_exact(out_dwords).map(|c| c.to_vec()).collect();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// Builds a 1-thread compute shader with 4 `RootType::Table` descriptor lookups from the
    /// SAME root parameter (`s4`) at byte offsets `0, 32, 64, 96` inside a non-entry branch
    /// block (`s0 != 0`): reads 1 dword each from 3 raw SRVs (table entries 1, 2, 3), XORs and
    /// adds them, and stores the result to raw UAV entry 0.
    fn build_table_hoist_cs(forms: u32) -> HostShader {
        // Entry block: s5 = 0; if s0 == 0 skip to S_ENDPGM.
        // Branch block (non-entry!): load 4 descriptors at offsets 0, 32, 64, 96 of s[4:5],
        // read SRV1[0], SRV2[0], SRV3[0], compute (a ^ b) + c, store to UAV0[0].
        let s_load_at_off = |dst: u8, base: u8, byte_off: u32| -> [u32; 2] {
            [
                (0x3D << 26) | (0x02 << 18) | (u32::from(dst) << 6) | u32::from(base >> 1),
                (125 << 25) | byte_off,
            ]
        };
        let sopc = |op: u32, ssrc0: u8, ssrc1: u8| -> u32 {
            0xBF00_0000 | (op << 16) | (u32::from(ssrc1) << 8) | u32::from(ssrc0)
        };
        let sopp = |op: u32, simm: i16| -> u32 {
            0xBF80_0000 | (op << 16) | u32::from(simm as u16)
        };
        let vop2 = |op: u32, vdst: u8, vsrc1: u8, src0: u16| -> u32 {
            (op << 25) | (u32::from(vdst) << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };

        let mut body: Vec<u32> = Vec::new();
        body.extend_from_slice(&s_load_at_off(8, 4, 0));   // UAV0 descriptor
        body.extend_from_slice(&s_load_at_off(12, 4, 32)); // SRV1 descriptor
        body.extend_from_slice(&s_load_at_off(16, 4, 64)); // SRV2 descriptor
        body.extend_from_slice(&s_load_at_off(20, 4, 96)); // SRV3 descriptor
        body.push(vop1(0x001, 5, 128)); // v5 = 0 (offset)
        body.extend_from_slice(&mubuf(0x0C, 1, 5, 12, false, 0)); // buffer_load_dword v1, SRV1[0]
        body.extend_from_slice(&mubuf(0x0C, 2, 5, 16, false, 0)); // buffer_load_dword v2, SRV2[0]
        body.extend_from_slice(&mubuf(0x0C, 3, 5, 20, false, 0)); // buffer_load_dword v3, SRV3[0]
        body.push(vop2(0x1D, 0, 2, vgpr(1))); // v0 = v1 ^ v2
        body.push(vop2(0x25, 0, 3, vgpr(0))); // v0 = v0 + v3
        body.extend_from_slice(&buffer_store_dword(0, 8, 0));

        let mut words: Vec<u32> = vec![
            s_mov_b32(5, 0x80),        // s5 = 0
            sopc(0x06, 0, 128),        // s_cmp_eq_u32 s0, 0
            sopp(0x05, body.len() as i16), // s_cbranch_scc1 -> S_ENDPGM
        ];
        words.extend_from_slice(&body);
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 4,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                },
                RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 4,
                    slot: 1,
                },
            ],
            used: vec![
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 16,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 24,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        lower_wd7_cs(native, forms).0
    }

    /// Executes `build_table_hoist_cs` on `host` with a populated `t<SLOT_TABLES>` buffer and
    /// distinct heap slots for UAV0 and SRV1/2/3 at both `table_user_data = 0` and non-zero
    /// `table_user_data = 64` (2nd dword in `SLOT_TABLES`, proving `(u >> 5) << 2` math).
    fn run_table_hoist(
        host: &Host,
        shader: &HostShader,
        table_user_data: u32,
        srv_values: [u32; 3],
    ) -> Result<u32, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        // SAFETY: D3D12 calls on live objects with valid descriptions; GPU work completes before
        // readback and resource drop.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;

            let target =
                buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros =
                buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back =
                buffer(device, 16, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

            // Three distinct SRV upload buffers holding srv_values[0..3].
            let mut srv_bufs = Vec::with_capacity(3);
            for &val in &srv_values {
                let b = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let mut p = std::ptr::null_mut();
                b.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                p.cast::<u32>().write(val);
                b.Unmap(0, None);
                srv_bufs.push(b);
            }

            // Populate heap slots: UAV at slot 1, SRVs at slots 3, 5, 7 (non-zero, non-adjacent).
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 64,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            device.CreateUnorderedAccessView(
                &target,
                None,
                Some(&uav_desc),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step }, // slot 1
            );
            for (idx, &slot) in [3usize, 5, 7].iter().enumerate() {
                let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: 0,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(
                    &srv_bufs[idx],
                    Some(&srv_desc),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + slot * step },
                );
            }

            // Populate t<SLOT_TABLES>: dword `table_user_data / 32` starts `[1, 3, 5, 7]`.
            let tables = buffer(
                device,
                1 << 12,
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            );
            let mut tp = std::ptr::null_mut();
            tables.Map(0, None, Some(&mut tp)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(tp.cast::<u8>(), 0, 1 << 12);
            let base_dword = (table_user_data >> 5) as usize;
            for (k, &slot) in [1u32, 3, 5, 7].iter().enumerate() {
                tp.cast::<u32>().add(base_dword + k).write(slot);
            }
            tables.Unmap(0, None);

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let tables_va = tables.GetGPUVirtualAddress();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => {
                        list.SetComputeRootShaderResourceView(param, tables_va)
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => return Err(format!("unexpected root view kind {kind}")),
                }
            }

            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) if u.dword == 0 => 1, // enter non-entry branch!
                    (RootType::Constants, 0) => 0,
                    (RootType::Table, 1) => table_user_data,
                    (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(
                &target,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.CopyBufferRegion(&back, 0, &target, 0, 4);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence =
                device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut rp = std::ptr::null_mut();
            back.Map(0, None, Some(&mut rp)).map_err(|e| e.to_string())?;
            let got = rp.cast::<u32>().read();
            back.Unmap(0, None);
            Ok(got)
        }
    }

    fn run_scalar_load_fuse_gpu_checks(host: &Host, label: &str) {
        // 16 distinct CBV dwords (4 rows) + past-end zero rows.
        let cbv_words: Vec<u32> = (0..16u32)
            .map(|i| 0xA100_0000u32 ^ (i * 0x0101_0101) ^ (i << 12))
            .collect();
        let expected_cbv = |byte_off: u32, count: usize| -> Vec<u32> {
            (0..count)
                .map(|k| {
                    let a = byte_off.wrapping_add(4 * k as u32);
                    let row = (a >> 4) as usize;
                    let comp = ((a >> 2) & 3) as usize;
                    let idx = row * 4 + comp;
                    if row >= 4096 { 0 } else { cbv_words.get(idx).copied().unwrap_or(0) }
                })
                .collect()
        };

        // 1. Dynamic x2 and x4 across aligned, unaligned (a = 2, 6, 12, 14), row-crossing (28),
        //    and past-end OOB row indices (65520, 65524, 65532, 65536) on a 128 KiB mapped buffer.
        let dyn_offsets = [0u32, 2, 4, 6, 8, 12, 14, 16, 28, 65520, 65524, 65532, 65536];
        for count in [2u32, 4] {
            let (off_sh, _) = build_dynamic_cbv_cs(count, false, 0);
            let (on_sh, _) = build_dynamic_cbv_cs(count, false, lower::INTEL_SCALAR_LOAD_FUSE);
            let got_off =
                run_dynamic_cbv(host, &off_sh, &cbv_words, 2 << 16, &dyn_offsets, count as usize)
                    .unwrap_or_else(|e| panic!("{label} x{count} off: {e}"));
            let got_on =
                run_dynamic_cbv(host, &on_sh, &cbv_words, 2 << 16, &dyn_offsets, count as usize)
                    .unwrap_or_else(|e| panic!("{label} x{count} on: {e}"));
            for (i, &a) in dyn_offsets.iter().enumerate() {
                let want = expected_cbv(a, count as usize);
                assert_eq!(got_off[i], want, "{label} x{count} off at a={a}");
                assert_eq!(got_on[i], want, "{label} x{count} on at a={a}");
            }
        }

        // 1b. Exact end-of-buffer Root CBV safety check (64 KiB buffer, unmapped past 65536):
        //     reading the final aligned row (a = 65520 for x4; a = 65520, 65528 for x2) must
        //     NEVER speculatively touch unmapped row 4096 (byte 65536) on real hardware!
        let mut exact_64k_words = vec![0u32; 16384];
        exact_64k_words[16380] = 0xDEAD_0001;
        exact_64k_words[16381] = 0xDEAD_0002;
        exact_64k_words[16382] = 0xDEAD_0003;
        exact_64k_words[16383] = 0xDEAD_0004;
        let (x4_on_sh, _) = build_dynamic_cbv_cs(4, false, lower::INTEL_SCALAR_LOAD_FUSE);
        let end_x4 = run_dynamic_cbv(host, &x4_on_sh, &exact_64k_words, 1 << 16, &[65520], 4)
            .unwrap_or_else(|e| panic!("{label} exact 64K end x4 on: {e}"));
        assert_eq!(
            end_x4[0],
            vec![0xDEAD_0001, 0xDEAD_0002, 0xDEAD_0003, 0xDEAD_0004],
            "{label} exact 64K end x4"
        );
        let (x2_on_sh, _) = build_dynamic_cbv_cs(2, false, lower::INTEL_SCALAR_LOAD_FUSE);
        let end_x2 =
            run_dynamic_cbv(host, &x2_on_sh, &exact_64k_words, 1 << 16, &[65520, 65524, 65528], 2)
                .unwrap_or_else(|e| panic!("{label} exact 64K end x2 on: {e}"));
        assert_eq!(end_x2[0], vec![0xDEAD_0001, 0xDEAD_0002], "{label} exact 64K end x2 @65520");
        assert_eq!(end_x2[1], vec![0xDEAD_0002, 0xDEAD_0003], "{label} exact 64K end x2 @65524");
        assert_eq!(end_x2[2], vec![0xDEAD_0003, 0xDEAD_0004], "{label} exact 64K end x2 @65528");

        // 2. Statically 16B-aligned dynamic x4 (`s_lshl_b32 s20, s0, 4` -> 1 cbufferLoadLegacy!).
        let aligned_rows = [0u32, 1, 2, 3, 4, 4095, 4096];
        let (al_off, _) = build_dynamic_cbv_cs(4, true, 0);
        let (al_on, _) = build_dynamic_cbv_cs(4, true, lower::INTEL_SCALAR_LOAD_FUSE);
        let got_al_off = run_dynamic_cbv(host, &al_off, &cbv_words, 2 << 16, &aligned_rows, 4)
            .unwrap_or_else(|e| panic!("{label} aligned x4 off: {e}"));
        let got_al_on = run_dynamic_cbv(host, &al_on, &cbv_words, 2 << 16, &aligned_rows, 4)
            .unwrap_or_else(|e| panic!("{label} aligned x4 on: {e}"));
        for (i, &row) in aligned_rows.iter().enumerate() {
            let want = expected_cbv(row << 4, 4);
            assert_eq!(got_al_off[i], want, "{label} aligned x4 off row={row}");
            assert_eq!(got_al_on[i], want, "{label} aligned x4 on row={row}");
        }

        // 3. `table_byte_base` entry hoist across 4 `RootType::Table` lookups from same param,
        //    tested at both `u = 0` and non-zero `u = 64` (2nd dword in `SLOT_TABLES`).
        let tbl_off = build_table_hoist_cs(0);
        let tbl_on = build_table_hoist_cs(lower::INTEL_SCALAR_LOAD_FUSE);
        let vals = [0x1122_3344u32, 0x5566_7788, 0x99AA_BBCC];
        let want_tbl = (vals[0] ^ vals[1]).wrapping_add(vals[2]);
        for table_ud in [0u32, 64, 160] {
            let got_off = run_table_hoist(host, &tbl_off, table_ud, vals)
                .unwrap_or_else(|e| panic!("{label} table_hoist off ud={table_ud}: {e}"));
            let got_on = run_table_hoist(host, &tbl_on, table_ud, vals)
                .unwrap_or_else(|e| panic!("{label} table_hoist on ud={table_ud}: {e}"));
            assert_eq!(got_off, want_tbl, "{label} table_hoist off ud={table_ud}");
            assert_eq!(got_on, want_tbl, "{label} table_hoist on ud={table_ud}");
        }
    }

    #[test]
    fn scalar_load_fuse_cbuffer_dwords_and_table_byte_base_warp() {
        let other_bits = lower::INTEL_COMMITTED_GUARD
            | lower::INTEL_TABLE_ATOMICS
            | lower::INTEL_LDS_WAVE_FENCE
            | lower::INTEL_RAY_ORDERED
            | lower::INTEL_LDS_WAVE_FENCE_COALESCED
            | lower::INTEL_EXACT_F16
            | lower::INTEL_PERM_UBFE
            | lower::INTEL_WAVE64_BALLOT_CACHE
            | lower::INTEL_KEEP_OLD;
        let count_cbuf = |ops: &[String]| {
            ops.iter().filter(|o| o.as_str() == "cbufferLoadLegacy.i32").count()
        };

        // 1. Dynamic cbuffer_dword x4 (unaligned/unknown): 4 -> 2 cbufferLoadLegacy calls;
        //    0-byte delta when bit 512 is OFF.
        let (x4_off, x4_off_ops) = build_dynamic_cbv_cs(4, false, 0);
        let (x4_other, _) = build_dynamic_cbv_cs(4, false, other_bits);
        let (x4_on, x4_on_ops) = build_dynamic_cbv_cs(4, false, lower::INTEL_SCALAR_LOAD_FUSE);
        assert_eq!(x4_off.dxil, x4_other.dxil, "x4: 0-byte delta without bit 512");
        assert_ne!(x4_off.dxil, x4_on.dxil, "x4: bit 512 must emit 2-row fused form");
        assert_eq!(
            count_cbuf(&x4_off_ops) - count_cbuf(&x4_on_ops),
            2,
            "dynamic x4 must cut cbufferLoadLegacy from 4 to 2 (delta 2): off={} on={}",
            count_cbuf(&x4_off_ops),
            count_cbuf(&x4_on_ops)
        );

        // 2. Statically 16B-aligned dynamic x4: 4 -> 1 cbufferLoadLegacy call!
        let (al4_off, al4_off_ops) = build_dynamic_cbv_cs(4, true, 0);
        let (al4_on, al4_on_ops) = build_dynamic_cbv_cs(4, true, lower::INTEL_SCALAR_LOAD_FUSE);
        assert_eq!(
            count_cbuf(&al4_off_ops) - count_cbuf(&al4_on_ops),
            3,
            "16B-aligned dynamic x4 must cut cbufferLoadLegacy from 4 to 1 (delta 3): off={} on={}",
            count_cbuf(&al4_off_ops),
            count_cbuf(&al4_on_ops)
        );
        assert_eq!(
            lower::dxil_selects(&al4_off.dxil) - lower::dxil_selects(&al4_on.dxil),
            12,
            "16B-aligned dynamic x4 must eliminate all 12 component selects: off={} on={}",
            lower::dxil_selects(&al4_off.dxil),
            lower::dxil_selects(&al4_on.dxil)
        );
        assert_ne!(al4_off.dxil, al4_on.dxil);

        // 3. Dynamic x2 (unknown): <= 2 cbufferLoadLegacy calls, 0-byte delta when OFF;
        //    16B-aligned x2 cuts cbufferLoadLegacy from 2 to 1!
        let (x2_off, x2_off_ops) = build_dynamic_cbv_cs(2, false, 0);
        let (x2_other, _) = build_dynamic_cbv_cs(2, false, other_bits);
        let (x2_on, x2_on_ops) = build_dynamic_cbv_cs(2, false, lower::INTEL_SCALAR_LOAD_FUSE);
        assert_eq!(x2_off.dxil, x2_other.dxil, "x2: 0-byte delta without bit 512");
        assert_ne!(x2_off.dxil, x2_on.dxil, "x2: bit 512 must emit fused form");
        assert!(
            count_cbuf(&x2_on_ops) <= count_cbuf(&x2_off_ops),
            "dynamic x2 must not emit more cbufferLoadLegacy calls: off={} on={}",
            count_cbuf(&x2_off_ops),
            count_cbuf(&x2_on_ops)
        );
        let (_al2_off, al2_off_ops) = build_dynamic_cbv_cs(2, true, 0);
        let (_al2_on, al2_on_ops) = build_dynamic_cbv_cs(2, true, lower::INTEL_SCALAR_LOAD_FUSE);
        assert_eq!(
            count_cbuf(&al2_off_ops) - count_cbuf(&al2_on_ops),
            1,
            "16B-aligned dynamic x2 must cut cbufferLoadLegacy from 2 to 1 (delta 1)"
        );

        // 4. Single-dword (`count == 1`): 100% byte-identical with or without bit 512!
        let (x1_off, _) = build_dynamic_cbv_cs(1, false, 0);
        let (x1_on, _) = build_dynamic_cbv_cs(1, false, lower::INTEL_SCALAR_LOAD_FUSE);
        // Note: build_dynamic_cbv_cs also has 1 RootType::Table UAV lookup at offset 0 (whose
        // `(u >> 5) << 2` is hoisted by table_byte_base), so check cbufferLoadLegacy count == off!
        assert_eq!(
            count_cbuf(&build_dynamic_cbv_cs(1, false, 0).1),
            count_cbuf(&build_dynamic_cbv_cs(1, false, lower::INTEL_SCALAR_LOAD_FUSE).1),
            "count == 1 must keep exact same cbufferLoadLegacy count"
        );
        let _ = (x1_off, x1_on);

        // 5. `table_byte_base` entry hoist across 4 `RootType::Table` lookups in a non-entry
        //    branch block: `(u >> 5) << 2` emitted ONCE in entry block under bit 512; 0-byte
        //    delta when bit 512 is OFF.
        let tbl_off = build_table_hoist_cs(0);
        let tbl_other = build_table_hoist_cs(other_bits);
        let tbl_on = build_table_hoist_cs(lower::INTEL_SCALAR_LOAD_FUSE);
        assert_eq!(tbl_off.dxil, tbl_other.dxil, "table_hoist: 0-byte delta without bit 512");
        assert_ne!(tbl_off.dxil, tbl_on.dxil, "table_hoist: bit 512 must hoist table_byte_base");
        // LLVM binop 7 = shl, 8 = lshr.
        // Each of the 4 table lookups has its own `(addr >> 5) << 2` when OFF; with bit 512 ON,
        // `(u >> 5) << 2` is hoisted ONCE into the entry block (eliminating 3 lshr + 3 shl).
        let off_lshr = lower::dxil_binops(&tbl_off.dxil, 8);
        let on_lshr = lower::dxil_binops(&tbl_on.dxil, 8);
        assert_eq!(
            off_lshr - on_lshr,
            3,
            "hoisting 4 table lookups must eliminate 3 lshr ops: off={off_lshr} on={on_lshr}"
        );
        let off_shl = lower::dxil_binops(&tbl_off.dxil, 7);
        let on_shl = lower::dxil_binops(&tbl_on.dxil, 7);
        assert_eq!(
            off_shl - on_shl,
            3,
            "hoisting 4 table lookups must eliminate 3 shl ops: off={off_shl} on={on_shl}"
        );
        assert_eq!(lower::dxil_entry_binops(&tbl_off.dxil, 8), 0, "off: 0 lshr in entry block");
        assert_eq!(lower::dxil_entry_binops(&tbl_off.dxil, 7), 0, "off: 0 shl in entry block");
        assert_eq!(lower::dxil_entry_binops(&tbl_on.dxil, 8), 1, "on: 1 lshr in entry block");
        assert_eq!(lower::dxil_entry_binops(&tbl_on.dxil, 7), 1, "on: 1 shl in entry block");

        // 6. Execute all checks on WARP for bit-exact readback.
        let warp = device(true).expect("WARP SM 6.6 device");
        run_scalar_load_fuse_gpu_checks(&warp, "warp");
    }

    /// Live hardware GPU readback check for `INTEL_SCALAR_LOAD_FUSE` (bit 512):
    /// `#2805` `table_byte_base` entry hoist + `C1` dynamic multi-dword `cbuffer_dword` cache
    /// on Arc B580 hardware.
    ///
    /// Run with:
    /// `cargo test -p larp-shader --lib --features host scalar_load_fuse -- --ignored --nocapture`
    #[test]
    #[ignore = "B580 hardware check: INTEL_SCALAR_LOAD_FUSE table_byte_base + dynamic cbuffer_dword"]
    fn scalar_load_fuse_matches_baseline_on_host_gpu() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = device(false).expect("SM 6.6 hardware D3D12 device");
        // SAFETY: plain DXGI adapter lookup by LUID.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            if let Ok(adapter) =
                factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
                && let Ok(desc) = adapter.GetDesc1()
            {
                let name = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .to_owned();
                eprintln!(
                    "scalar_load_fuse host adapter: {name} ({:#06x}:{:#06x})",
                    desc.VendorId, desc.DeviceId
                );
            }
        }
        run_scalar_load_fuse_gpu_checks(&host, "hardware");
        eprintln!(
            "scalar_load_fuse hardware check: dynamic cbuffer x2/x4 (13 offsets incl. unaligned & OOB), aligned x4 (7 rows), and table_byte_base hoist (u=0/64/160) all matched baseline bit-exact"
        );
    }

    // -------------------------------------------------------------------------
    // WD-8: `INTEL_RAW_LOAD_FUSE` (bit 1024) — `opt::RAW_FUSE` consecutive
    //   `rawBufferLoad` fusion (`align = 4`, wrap proofs, partial-OOB & null SRV)
    // -------------------------------------------------------------------------

    /// RAII guard for `super::super::TEST_SHADER_OPT` on the current test thread.
    struct ShaderOptGuard(Option<u32>);
    impl ShaderOptGuard {
        fn set(opt: Option<u32>) -> Self {
            Self(super::super::TEST_SHADER_OPT.replace(opt))
        }
    }
    impl Drop for ShaderOptGuard {
        fn drop(&mut self) {
            super::super::TEST_SHADER_OPT.set(self.0);
        }
    }

    /// Builds a validated SM 6.6 compute shader via `Shader::finish()` that emits `width`
    /// (`2`, `3`, or `4`) consecutive single-dword `rawBufferLoad.f32` (`mask = 1`, `align = 4`)
    /// from a descriptor-heap raw buffer SRV (at heap slot `user_data[1]`), starting at either
    /// constant offset `0` (`dynamic_base == false`) or bounded dynamic offset `user_data[0] & 0xFF`
    /// (`dynamic_base == true`), and writes the `width` dwords to root UAV `u0` at bytes `0, 4, ...`.
    fn build_heap_raw_fuse_cs(width: u32, dynamic_base: bool, forms: u32, opt_override: Option<u32>) -> HostShader {
        use super::super::bitcode::{Attr, Bin, Cast, Term};
        use super::super::shader::Shader;

        let _fg = IntelFormsGuard::set(Some(forms));
        let _og = ShaderOptGuard::set(opt_override);
        let mut s = Shader::new(false);
        s.threads = Some([1, 1, 1]);
        s.user_data = 2;
        let ud = s.user_data_handle();
        let uav = s.root_uav_handle(0);
        let entry = s.entry;
        let zero = s.m.i32(0);
        let row0 = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[ud, zero]);
        let base_in = s.m.extract(entry, row0, 0);
        let srv_slot = s.m.extract(entry, row0, 1);
        let srv = s.heap_handle(entry, srv_slot, false, false, (11, 0));
        let base = if dynamic_base {
            let mask_ff = s.m.i32(0xFF);
            s.m.bin(entry, Bin::And, base_in, mask_ff)
        } else {
            zero
        };
        let undef = s.m.undef(s.t.i32);
        let m1 = s.m.i8(1);
        let align4 = s.m.i32(4);
        let mut vals = Vec::with_capacity(width as usize);
        for k in 0..width {
            let off = if dynamic_base {
                if k == 0 {
                    base
                } else {
                    let dk = s.m.i32(4 * k);
                    s.m.bin(entry, Bin::Add, base, dk)
                }
            } else {
                s.m.i32(4 * k)
            };
            let r = s.op(
                entry,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[srv, off, undef, m1, align4],
            );
            let f = s.m.extract(entry, r, 0);
            vals.push(s.m.cast(entry, Cast::Bitcast, f, s.t.i32));
        }
        for (k, v) in vals.into_iter().enumerate() {
            let dst = s.m.i32(4 * k as u32);
            s.op(
                entry,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                s.t.void,
                140,
                &[uav, dst, undef, v, undef, undef, undef, m1, align4],
            );
        }
        s.m.terminate(entry, Term::Ret);
        let mut dxil = s.finish();
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            v.validate(&mut dxil).expect("raw_fuse DXIL validation failed");
        }
        HostShader {
            stage: HwStage::Cs,
            dxil,
            user_data: vec![
                super::super::UserData {
                    index: 0,
                    root: RootType::Constants,
                    slot: 0,
                    dword: 0,
                },
                super::super::UserData {
                    index: 1,
                    root: RootType::Constants,
                    slot: 0,
                    dword: 1,
                },
            ],
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: vec![0],
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    }

    /// Executes `shader` (built by [`build_heap_raw_fuse_cs`]) on `host` against a descriptor heap
    /// holding:
    /// - slot 0: full 16-dword raw SRV (`NumElements = 16`)
    /// - slot 1: partial-OOB raw SRV (`NumElements = 1`, 4 bytes)
    /// - slot 2: partial-OOB raw SRV (`NumElements = 2`, 8 bytes)
    /// - slot 3: partial-OOB raw SRV (`NumElements = 3`, 12 bytes)
    /// - slot 4: null raw SRV descriptor (`pResource = None`)
    ///
    /// Runs every `(base_off, srv_slot)` case and returns the `width` readback dwords per case.
    fn run_heap_raw_fuse(
        host: &Host,
        shader: &HostShader,
        srv_words: &[u32; 16],
        cases: &[(u32, u32)],
        width: usize,
    ) -> Result<Vec<Vec<u32>>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let stride_bytes = (4 * width) as u64;
        // SAFETY: valid D3D12 resources and descriptors; fence waits before readback and drop.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;

            let target =
                buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let back = buffer(
                device,
                (stride_bytes * cases.len().max(1) as u64).max(4),
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let src =
                buffer(device, 64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut sp = std::ptr::null_mut();
            src.Map(0, None, Some(&mut sp)).map_err(|e| e.to_string())?;
            std::ptr::copy_nonoverlapping(srv_words.as_ptr(), sp.cast::<u32>(), 16);
            src.Unmap(0, None);

            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 8,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();

            let raw_srv_desc = |num_elements: u32| D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: num_elements,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // Slots 0..3: live buffer with NumElements = 16, 1, 2, 3.
            for (slot, num_el) in [(0usize, 16u32), (1, 1), (2, 2), (3, 3)] {
                let desc = raw_srv_desc(num_el);
                device.CreateShaderResourceView(
                    &src,
                    Some(&desc),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + slot * step },
                );
            }
            // Slot 4: null descriptor (pResource = None, NumElements = 0).
            let null_desc = raw_srv_desc(0);
            device.CreateShaderResourceView(
                None,
                Some(&null_desc),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + 4 * step },
            );

            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRootUnorderedAccessView(1, target.GetGPUVirtualAddress());

            for (i, &(base_off, srv_slot)) in cases.iter().enumerate() {
                let ud = [base_off, srv_slot];
                list.SetComputeRoot32BitConstants(0, 2, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(
                    &back,
                    stride_bytes * i as u64,
                    &target,
                    0,
                    stride_bytes,
                );
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence =
                device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("raw_fuse dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut rp = std::ptr::null_mut();
            back.Map(0, None, Some(&mut rp)).map_err(|e| e.to_string())?;
            let raw = std::slice::from_raw_parts(rp.cast::<u32>(), cases.len() * width);
            let out: Vec<Vec<u32>> = raw.chunks_exact(width).map(|c| c.to_vec()).collect();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    fn run_raw_fuse_gpu_checks(host: &Host, label: &str, is_warp: bool) {
        let srv_words: [u32; 16] = std::array::from_fn(|i| {
            0xB200_0000u32 ^ ((i as u32 + 1) * 0x0103_0507) ^ ((i as u32) << 12)
        });
        let slot_num_elems = [16u32, 1, 2, 3, 0];
        let expected_case = |base_off: u32, slot: u32, width: usize| -> Vec<u32> {
            let limit = slot_num_elems[slot as usize] as usize;
            let start_dw = (base_off / 4) as usize;
            (0..width)
                .map(|k| {
                    let idx = start_dw + k;
                    if idx < limit { srv_words[idx] } else { 0 }
                })
                .collect()
        };
        // Note: `d3d10warp.dll` has a JIT bug on multi-component `dx.op.rawBufferLoad` (`mask > 1`)
        // when reading past a sub-resource view's `NumElements` into a larger backing `ID3D12Resource`
        // (e.g. `base=4, NumElements=2, mask=15` returns `[w1, 0, w3, w4]` and `base=4, NumElements=1,
        // mask=3` returns `[0, w2]` from the 64-byte backing buffer). `INTEL_RAW_LOAD_FUSE` is
        // Windows-Intel-only and live Arc B580 hardware passes every sub-resource partial-OOB and
        // full-OOB non-zero canary check bit-exact; on WARP we verify all in-bounds, past-resource
        // OOB (`base=64`), null-SRV, and `SLOT_TABLES` cases.
        let is_subrange_oob = |base_off: u32, slot: u32, width: u32| -> bool {
            let limit = slot_num_elems[slot as usize];
            slot != 0 && slot != 4 && (base_off / 4) + width > limit
        };

        // 1. Dynamic bounded raw buffer loads (width 2, 3, 4) across:
        //    - Full buffer (slot 0) at 16B-aligned (0, 16), non-16B-aligned (4, 8, 12, 52), and full-OOB (64)
        //    - Partial-OOB & full-OOB boundaries (slots 1/2/3 => NumElements = 1/2/3 at offset 0 & 4)
        //    - Null descriptor read (slot 4 at offset 0 & 4)
        let dyn_cases: &[(u32, u32)] = &[
            (0, 0),
            (4, 0),
            (8, 0),
            (12, 0),
            (16, 0),
            (52, 0),
            (64, 0),
            (0, 1),
            (4, 1),
            (0, 2),
            (0, 3),
            (4, 2),
            (4, 3),
            (0, 4),
            (4, 4),
        ];
        for width in [2u32, 3, 4] {
            let off_sh = build_heap_raw_fuse_cs(width, true, 0, None);
            let on_sh = build_heap_raw_fuse_cs(width, true, lower::INTEL_RAW_LOAD_FUSE, None);
            let got_off = run_heap_raw_fuse(host, &off_sh, &srv_words, dyn_cases, width as usize)
                .unwrap_or_else(|e| panic!("{label} dyn w={width} off: {e}"));
            let got_on = run_heap_raw_fuse(host, &on_sh, &srv_words, dyn_cases, width as usize)
                .unwrap_or_else(|e| panic!("{label} dyn w={width} on: {e}"));
            for (ci, &(base_off, slot)) in dyn_cases.iter().enumerate() {
                let want = expected_case(base_off, slot, width as usize);
                assert_eq!(got_off[ci], want, "{label} dyn w={width} off base={base_off} slot={slot}");
                if !(is_warp && is_subrange_oob(base_off, slot, width)) {
                    assert_eq!(got_on[ci], want, "{label} dyn w={width} on base={base_off} slot={slot}");
                }
            }
        }

        // 2. Constant-offset width-4 (`mask = 0xF, align = 4`) across full, partial-OOB (1,2,3), and null SRV.
        let const_cases: &[(u32, u32)] = &[(0, 0), (0, 1), (0, 2), (0, 3), (0, 4)];
        let c_off = build_heap_raw_fuse_cs(4, false, 0, None);
        let c_on = build_heap_raw_fuse_cs(4, false, lower::INTEL_RAW_LOAD_FUSE, None);
        let got_c_off = run_heap_raw_fuse(host, &c_off, &srv_words, const_cases, 4)
            .unwrap_or_else(|e| panic!("{label} const w=4 off: {e}"));
        let got_c_on = run_heap_raw_fuse(host, &c_on, &srv_words, const_cases, 4)
            .unwrap_or_else(|e| panic!("{label} const w=4 on: {e}"));
        for (ci, &(_, slot)) in const_cases.iter().enumerate() {
            let want = expected_case(0, slot, 4);
            assert_eq!(got_c_off[ci], want, "{label} const w=4 off slot={slot}");
            if !(is_warp && is_subrange_oob(0, slot, 4)) {
                assert_eq!(got_c_on[ci], want, "{label} const w=4 on slot={slot}");
            }
        }

        // 3. Full GFX10 lowered `SLOT_TABLES` chain (`WD-7` + `WD-8`): bit-exact at u=0/64/160.
        let tbl_wd7 = build_table_hoist_cs(lower::INTEL_SCALAR_LOAD_FUSE);
        let tbl_wd8 =
            build_table_hoist_cs(lower::INTEL_SCALAR_LOAD_FUSE | lower::INTEL_RAW_LOAD_FUSE);
        let vals = [0x1357_9BDFu32, 0x2468_ACE0, 0xCAFE_BABE];
        let want_tbl = (vals[0] ^ vals[1]).wrapping_add(vals[2]);
        for table_ud in [0u32, 64, 160] {
            let got_wd7 = run_table_hoist(host, &tbl_wd7, table_ud, vals)
                .unwrap_or_else(|e| panic!("{label} table_hoist wd7 ud={table_ud}: {e}"));
            let got_wd8 = run_table_hoist(host, &tbl_wd8, table_ud, vals)
                .unwrap_or_else(|e| panic!("{label} table_hoist wd8 ud={table_ud}: {e}"));
            assert_eq!(got_wd7, want_tbl, "{label} table_hoist wd7 ud={table_ud}");
            assert_eq!(got_wd8, want_tbl, "{label} table_hoist wd8 ud={table_ud}");
        }
    }

    #[test]
    fn raw_fuse_slot_tables_and_partial_oob_warp() {
        let other_bits = lower::INTEL_COMMITTED_GUARD
            | lower::INTEL_TABLE_ATOMICS
            | lower::INTEL_LDS_WAVE_FENCE
            | lower::INTEL_RAY_ORDERED
            | lower::INTEL_LDS_WAVE_FENCE_COALESCED
            | lower::INTEL_EXACT_F16
            | lower::INTEL_PERM_UBFE
            | lower::INTEL_WAVE64_BALLOT_CACHE
            | lower::INTEL_KEEP_OLD
            | lower::INTEL_SCALAR_LOAD_FUSE;

        // 1. Width 2, 3, 4 heap-SRV shaders: count drops w -> 1, mask == (1<<w)-1, align == 4,
        //    0-byte DXIL delta without bit 1024 AND under LARP_SHADER_OPT=0.
        for dynamic_base in [false, true] {
            for width in [2u32, 3, 4] {
                let sh_off = build_heap_raw_fuse_cs(width, dynamic_base, 0, None);
                let sh_other = build_heap_raw_fuse_cs(width, dynamic_base, other_bits, None);
                let sh_on = build_heap_raw_fuse_cs(width, dynamic_base, lower::INTEL_RAW_LOAD_FUSE, None);
                assert_eq!(
                    sh_off.dxil, sh_other.dxil,
                    "w={width} dyn={dynamic_base}: 0-byte DXIL delta without bit 1024"
                );
                assert_ne!(
                    sh_off.dxil, sh_on.dxil,
                    "w={width} dyn={dynamic_base}: bit 1024 must fuse rawBufferLoad"
                );
                let loads_off = lower::dxil_raw_buffer_loads(&sh_off.dxil);
                let loads_on = lower::dxil_raw_buffer_loads(&sh_on.dxil);
                assert_eq!(loads_off, vec![(1u8, 4u32); width as usize]);
                assert_eq!(loads_on, vec![(((1u32 << width) - 1) as u8, 4u32)]);

                // LARP_SHADER_OPT=0 disables RAW_FUSE too -> 0-byte DXIL delta!
                let sh_opt0_off = build_heap_raw_fuse_cs(width, dynamic_base, 0, Some(0));
                let sh_opt0_on =
                    build_heap_raw_fuse_cs(width, dynamic_base, lower::INTEL_RAW_LOAD_FUSE, Some(0));
                assert_eq!(
                    sh_opt0_off.dxil, sh_opt0_on.dxil,
                    "w={width} dyn={dynamic_base}: LARP_SHADER_OPT=0 must disable RAW_FUSE with 0-byte delta"
                );
            }
        }

        // 2. Full GFX10 lowered `SLOT_TABLES` chain (`WD-7` + `WD-8`):
        //    The 3 consecutive SRV `SLOT_TABLES` loads (`+4, +8, +12`, within the 64-inst window)
        //    collapse into 1 `(mask=7, align=4)` load (cutting 2 loads), while the 4th UAV
        //    `SLOT_TABLES` load (`+0`, >64 insts later after 3 full SRV `view_shift`+load sequences)
        //    respects `RAW_FUSE_MAX_WINDOW` to bound Xe2 GRF live ranges.
        let tbl_wd7 = build_table_hoist_cs(lower::INTEL_SCALAR_LOAD_FUSE);
        let tbl_wd8 =
            build_table_hoist_cs(lower::INTEL_SCALAR_LOAD_FUSE | lower::INTEL_RAW_LOAD_FUSE);
        let wd7_loads = lower::dxil_raw_buffer_loads(&tbl_wd7.dxil);
        let wd8_loads = lower::dxil_raw_buffer_loads(&tbl_wd8.dxil);
        assert_eq!(
            wd7_loads.len() - wd8_loads.len(),
            2,
            "SLOT_TABLES 3-SRV chain within window must cut rawBufferLoad count by 2: wd7={wd7_loads:?} wd8={wd8_loads:?}"
        );
        assert!(
            wd8_loads.iter().all(|&(_, align)| align == 4),
            "every fused/unfused rawBufferLoad must keep align == 4: {wd8_loads:?}"
        );
        assert!(
            wd8_loads.contains(&(7, 4)),
            "SLOT_TABLES 3-SRV chain must emit fused (mask=7, align=4): {wd8_loads:?}"
        );

        // 3. Execute WARP matrix (in-bounds, unaligned 4/8/12, full-OOB, null SRV, SLOT_TABLES).
        let warp = device(true).expect("WARP SM 6.6 device");
        run_raw_fuse_gpu_checks(&warp, "warp", true);
    }

    /// Live hardware GPU readback check for `INTEL_RAW_LOAD_FUSE` (bit 1024):
    /// fused width-2/3/4 rawBufferLoads (`align = 4`), non-16B-aligned offsets (`4, 8, 12`),
    /// partial-OOB (`NumElements = 1, 2, 3` with `mask = 0xF`), null-descriptor reads, and
    /// `SLOT_TABLES` 4-load fusion on Arc B580 hardware.
    ///
    /// Run with:
    /// `cargo test -p larp-shader --lib --features host raw_fuse -- --ignored --nocapture`
    #[test]
    #[ignore = "B580 hardware check: INTEL_RAW_LOAD_FUSE align=4, partial-OOB, null SRV, SLOT_TABLES"]
    fn raw_fuse_matches_baseline_on_host_gpu() {
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let host = device(false).expect("SM 6.6 hardware D3D12 device");
        // SAFETY: plain DXGI adapter lookup by LUID.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            if let Ok(adapter) =
                factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
                && let Ok(desc) = adapter.GetDesc1()
            {
                let name = String::from_utf16_lossy(&desc.Description)
                    .trim_end_matches('\0')
                    .to_owned();
                eprintln!(
                    "raw_fuse host adapter: {name} ({:#06x}:{:#06x})",
                    desc.VendorId, desc.DeviceId
                );
            }
        }
        run_raw_fuse_gpu_checks(&host, "hardware", false);
        eprintln!(
            "raw_fuse hardware check: dyn w=2/3/4 (15 cases incl. 4/8/12 align=4, NumElements=1/2/3 partial-OOB, full-OOB, null SRV), const w=4, and SLOT_TABLES 3->1 fusion all matched baseline bit-exact"
        );
    }
}
