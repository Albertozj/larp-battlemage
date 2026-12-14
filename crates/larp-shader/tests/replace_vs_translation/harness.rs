//! The machinery of `replace_vs_translation`: a console program's translation and another DXIL
//! in its place (a replacement, an older translation), each dispatched once per case on its own
//! copy of the same seeded inputs, under the translation's root signature, and every unordered
//! view of the two runs compared dword for dword.
//!
//! What the host binds is made as the layer makes it for a program (`emit` module notes, the
//! replacement README):
//! - a view heap of 1,000,000 slots, its null slot 999,999 and the end of the title's slots
//!   606,782 as `shaders/replace/view_heap_layout.hlsli` has them, so the translation's clamps and
//!   the replacement's are the same; the heap view of title memory at slot 606,783;
//! - the tables' lists (`t252 space1`): the table of root parameter `s` at list dword
//!   `TABLE_DWORDS * s`, its user-data dword that times 32; an entry's dword is its view's slot,
//!   with a raw view's shift in bits 28-29, or for a constant view `CONSTANTS_IN_HEAP` and the
//!   offset of its bytes in the heap view in units of 16 bytes;
//! - `t253` (shifts), `t255` (strides) and title memory by address (`t254`, `u253`) when the
//!   translation declares them; a title root view (none in the described programs) reads zeros.
//!
//! A replacement installed in the game makes the layer take every table entry as a view's slot
//! alone (`shader_replace.rs`, `slot_views`), so buffer views are never named by their bytes'
//! place here; constant views are, in the cases that say so.

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(feature = "host")]
use larp_shader::emit::host::Host;
use larp_shader::emit::{self, HostShader};
use larp_shader::{Container, FourCC, HwStage, ResourceType, RootType};
#[cfg(not(feature = "host"))]
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

/// Minimal D3D12 compute host matching `larp_shader::emit::host::Host` when compiled without
/// `--features host`, using the crate's `[target.'cfg(windows)'.dev-dependencies]`.
#[cfg(not(feature = "host"))]
pub struct Host {
    pub device: ID3D12Device,
}

#[cfg(not(feature = "host"))]
impl Host {
    pub fn new() -> Result<Self, String> {
        let warp = std::env::var("LARP_WARP").is_ok_and(|v| v == "1");
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            if std::env::var_os("LARP_D3D12_DEBUG").is_some() {
                let mut debug: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(debug) = debug
                {
                    debug.EnableDebugLayer();
                }
            }
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(made) = &device {
                    let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                    if let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                        && let Ok(desc) = adapter.GetDesc1()
                        && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                    {
                        return Err("the default device is the software adapter".to_owned());
                    }
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("the device supports SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    pub fn root_signature_for(
        &self,
        stages: &[(&HostShader, D3D12_SHADER_VISIBILITY)],
    ) -> Result<ID3D12RootSignature, String> {
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = stages
            .iter()
            .map(|&(s, vis)| D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: emit::USER_DATA_SPACE,
                        Num32BitValues: s.user_data_dwords().max(1),
                    },
                },
                ShaderVisibility: vis,
            })
            .collect();
        let mut views: Vec<(u8, u8)> = stages
            .iter()
            .flat_map(|(s, _)| {
                let cbvs = s.root_cbvs.iter().map(|&r| (r, 0));
                let srvs = s.root_srvs.iter().map(|&r| (r, 1));
                cbvs.chain(srvs).chain(s.root_uavs.iter().map(|&r| (r, 2)))
            })
            .collect();
        views.sort_unstable();
        views.dedup();
        for (slot, kind) in views {
            params.push(D3D12_ROOT_PARAMETER1 {
                ParameterType: match kind {
                    1 => D3D12_ROOT_PARAMETER_TYPE_SRV,
                    2 => D3D12_ROOT_PARAMETER_TYPE_UAV,
                    _ => D3D12_ROOT_PARAMETER_TYPE_CBV,
                },
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(slot),
                        RegisterSpace: emit::ROOT_CBV_SPACE,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
        }
        let mut samplers = Vec::new();
        for &(s, vis) in stages {
            for (n, d) in s.static_samplers.iter().enumerate() {
                let [u, v, w] = d.address.map(|a| D3D12_TEXTURE_ADDRESS_MODE(a as i32));
                samplers.push(D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(d.filter as i32),
                    AddressU: u,
                    AddressV: v,
                    AddressW: w,
                    MipLODBias: d.mip_lod_bias,
                    MaxAnisotropy: d.max_anisotropy,
                    ComparisonFunc: D3D12_COMPARISON_FUNC(d.comparison as i32),
                    BorderColor: D3D12_STATIC_BORDER_COLOR(d.border as i32),
                    MinLOD: d.min_lod,
                    MaxLOD: d.max_lod,
                    ShaderRegister: n as u32,
                    RegisterSpace: emit::SAMPLER_SPACE,
                    ShaderVisibility: vis,
                });
            }
        }
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    NumStaticSamplers: samplers.len() as u32,
                    pStaticSamplers: samplers.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                        | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                },
            },
        };
        // SAFETY: the description points at live arrays.
        unsafe {
            let mut blob = None;
            let mut error = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)).map_err(err)?;
            let blob: ID3DBlob = blob.ok_or("no root signature blob")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            self.device.CreateRootSignature(0, bytes).map_err(err)
        }
    }

    pub fn compute_pipeline_with(
        &self,
        root: &ID3D12RootSignature,
        cs: &[u8],
    ) -> Result<ID3D12PipelineState, String> {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the descriptor never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(root) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: cs.as_ptr().cast(), BytecodeLength: cs.len() },
            ..Default::default()
        };
        // SAFETY: the description points at live data.
        unsafe { self.device.CreateComputePipelineState(&desc) }.map_err(|e| self.explained(e))
    }

    fn explained(&self, e: windows::core::Error) -> String {
        let mut text = err(e);
        let Ok(queue) = self.device.cast::<ID3D12InfoQueue>() else {
            return text;
        };
        // SAFETY: each message is read into a buffer of the size the queue asks for.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut len).is_ok() {
                    let m = &*message;
                    let bytes = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    text.push_str(" | ");
                    text.push_str(&String::from_utf8_lossy(bytes));
                }
            }
            queue.ClearStoredMessages();
        }
        text
    }
}

/// The view heap of a replacement's 1,000,000-slot build (`view_heap_layout.hlsli`).
pub const HEAP_SIZE: u32 = 1_000_000;
pub const NULL_SLOT: u32 = HEAP_SIZE - 1;
/// The null slot that ends the title's slots (`descriptor::host::title_end`).
pub const TITLE_LIMIT: u32 = NULL_SLOT - 1 - (1 << 17) - (1 << 18);
/// The raw view of title memory constants are read through by offset.
pub const HEAP_VIEW: u32 = TITLE_LIMIT + 1;
/// The described views take slots from here, in their order.
const FIRST_SLOT: u32 = 16;
/// List dwords per table (root parameters 0 to 7).
const TABLE_DWORDS: u32 = 2048;
const TABLES: u32 = 8;

/// The user-data dword of a view table of root parameter `slot`.
pub fn table_dword(slot: u8) -> u32 {
    assert!(u32::from(slot) < TABLES, "table of root parameter {slot}: the harness lists tables 0 to 7");
    u32::from(slot) * TABLE_DWORDS * 32
}

/// The repository (this crate's manifest is `crates/larp-shader`).
pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

// ---------------------------------------------------------------------------------------------
// What a program is described by.

/// splitmix64: the inputs of a case are a function of its seed.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed ^ 0x6a09_e667_f3bc_c909)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform in [0, 1).
    pub fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }

    pub fn below(&mut self, n: u32) -> u32 {
        (self.next_u64() % u64::from(n.max(1))) as u32
    }
}

/// A view a table entry names, as the translation reads it.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    /// A table's constant view: its bytes, read raw at byte 0 of a raw view at its slot, or in
    /// the heap view by offset (`Case::constants_in_heap`).
    Constants { bytes: u32 },
    /// `ByteAddressBuffer`: a raw view, shifted by `Case::raw_shift`; `stride` the console
    /// descriptor's (1 a byte address buffer's; `t255` holds it for indexed reads).
    RawSrv { bytes: u32, stride: u32 },
    /// `RWByteAddressBuffer`.
    RawUav { bytes: u32, stride: u32 },
    /// `Buffer<float4>` of this format.
    #[allow(dead_code, reason = "no described program reads one yet")]
    TypedSrv { format: DXGI_FORMAT, elements: u32 },
    /// `RWBuffer<float4>` of this format.
    TypedUav { format: DXGI_FORMAT, elements: u32 },
    Tex2d { format: DXGI_FORMAT, width: u32, height: u32, uav: bool },
    Tex3d { format: DXGI_FORMAT, width: u32, height: u32, depth: u32, uav: bool },
}

pub fn texel_bytes(format: DXGI_FORMAT) -> u32 {
    let four = [
        DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R32_UINT,
        DXGI_FORMAT_R32_SINT,
        DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16_UINT,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R11G11B10_FLOAT,
        DXGI_FORMAT_R10G10B10A2_UNORM,
    ];
    let eight = [
        DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R32G32_UINT,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_UINT,
    ];
    let sixteen = [DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R32G32B32A32_UINT, DXGI_FORMAT_R32G32B32A32_SINT];
    if four.contains(&format) {
        4
    } else if eight.contains(&format) {
        8
    } else if sixteen.contains(&format) {
        16
    } else if [DXGI_FORMAT_R16_FLOAT, DXGI_FORMAT_R16_UINT].contains(&format) {
        2
    } else {
        panic!("format {format:?}: add its texel size to texel_bytes")
    }
}

fn integer_format(format: DXGI_FORMAT) -> Option<bool> {
    let unsigned = [
        DXGI_FORMAT_R32_UINT,
        DXGI_FORMAT_R16G16_UINT,
        DXGI_FORMAT_R32G32_UINT,
        DXGI_FORMAT_R16G16B16A16_UINT,
        DXGI_FORMAT_R32G32B32A32_UINT,
        DXGI_FORMAT_R16_UINT,
    ];
    let signed = [DXGI_FORMAT_R32_SINT, DXGI_FORMAT_R32G32B32A32_SINT];
    if unsigned.contains(&format) {
        Some(false)
    } else if signed.contains(&format) {
        Some(true)
    } else {
        None
    }
}

impl Kind {
    pub fn uav(&self) -> bool {
        match *self {
            Kind::RawUav { .. } | Kind::TypedUav { .. } => true,
            Kind::Tex2d { uav, .. } | Kind::Tex3d { uav, .. } => uav,
            _ => false,
        }
    }

    pub fn raw(&self) -> bool {
        matches!(self, Kind::RawSrv { .. } | Kind::RawUav { .. })
    }

    /// Bytes of the view's data (as the console sees it: without a raw view's shift).
    pub fn bytes(&self) -> usize {
        match *self {
            Kind::Constants { bytes } | Kind::RawSrv { bytes, .. } | Kind::RawUav { bytes, .. } => bytes as usize,
            Kind::TypedSrv { format, elements } | Kind::TypedUav { format, elements } => {
                (texel_bytes(format) * elements) as usize
            }
            Kind::Tex2d { format, width, height, .. } => (texel_bytes(format) * width * height) as usize,
            Kind::Tex3d { format, width, height, depth, .. } => {
                (texel_bytes(format) * width * height * depth) as usize
            }
        }
    }

    /// Where dword `dword` of the data lies, for a report.
    pub fn locate(&self, dword: usize) -> String {
        let b = dword * 4;
        match *self {
            Kind::Constants { .. } | Kind::RawSrv { .. } | Kind::RawUav { .. } => format!("byte {b:#x}"),
            Kind::TypedSrv { format, .. } | Kind::TypedUav { format, .. } => {
                let t = texel_bytes(format) as usize;
                format!("element {} dword {}", b / t, (b % t) / 4)
            }
            Kind::Tex2d { format, width, .. } => {
                let t = texel_bytes(format) as usize;
                let i = b / t;
                format!("texel ({}, {}) dword {}", i % width as usize, i / width as usize, (b % t) / 4)
            }
            Kind::Tex3d { format, width, height, .. } => {
                let t = texel_bytes(format) as usize;
                let i = b / t;
                let (w, h) = (width as usize, height as usize);
                format!("texel ({}, {}, {}) dword {}", i % w, (i / w) % h, i / (w * h), (b % t) / 4)
            }
        }
    }
}

/// How a view's data is made before a case's own values.
#[derive(Clone, Copy, Debug)]
pub enum Fill {
    Zero,
    /// Random dwords.
    Bits,
    /// Uniform floats in [lo, hi).
    Floats(f32, f32),
}

#[derive(Clone, Debug)]
pub struct View {
    pub name: &'static str,
    /// The root parameter of its table.
    pub table: u8,
    /// The byte of its descriptor in the table (a multiple of 32).
    pub byte: u32,
    pub kind: Kind,
    pub fill: Fill,
}

#[derive(Clone, Debug)]
pub struct Case {
    pub name: String,
    pub seed: u64,
    pub groups: [u32; 3],
    /// Constant views in the heap view (`CONSTANTS_IN_HEAP`), else each at its own slot.
    pub constants_in_heap: bool,
    /// The bytes (0, 4, 8, 12) every raw view begins before the console's view.
    pub raw_shift: u32,
    /// Dwords set after the fill: view, byte, value.
    pub set: Vec<(&'static str, u32, u32)>,
    /// For the program's `edit`.
    pub mode: u32,
}

impl Case {
    pub fn new(name: &str, seed: u64, groups: [u32; 3]) -> Self {
        Case {
            name: name.to_owned(),
            seed,
            groups,
            constants_in_heap: false,
            raw_shift: 0,
            set: Vec::new(),
            mode: 0,
        }
    }

    pub fn in_heap(mut self) -> Self {
        self.constants_in_heap = true;
        self
    }

    pub fn shift(mut self, bytes: u32) -> Self {
        assert!(matches!(bytes, 0 | 4 | 8 | 12));
        self.raw_shift = bytes;
        self
    }

    pub fn set(mut self, view: &'static str, byte: u32, value: u32) -> Self {
        self.set.push((view, byte, value));
        self
    }

    pub fn setf(self, view: &'static str, byte: u32, value: f32) -> Self {
        self.set(view, byte, value.to_bits())
    }

    pub fn mode(mut self, mode: u32) -> Self {
        self.mode = mode;
        self
    }
}

/// What the console allows at a place where the two runs differ: dword `dword` of the data of
/// view `view` may be `value` (`Program::model`). Several for one dword: any of them (groups that
/// race to write it, the console's order not fixed).
#[derive(Clone, Copy, Debug)]
pub struct Expect {
    pub view: usize,
    pub dword: usize,
    pub value: u32,
}

pub type Edit = fn(&Program, &Case, &mut Inputs);
pub type Model = fn(&Program, &Case, &Inputs, &Outputs) -> Vec<Expect>;

pub struct Program {
    pub hash: &'static str,
    pub what: &'static str,
    pub views: Vec<View>,
    /// The title's root constants: root parameter, dword, value (0 for any other).
    pub root_constants: Vec<(u8, u32, u32)>,
    pub cases: Vec<Case>,
    /// Edge values made per case after its `set` (patterns over several views).
    pub edit: Option<Edit>,
    /// Where the console's own nondeterminism lets the other DXIL differ from the translation:
    /// the values the console gives there, from the inputs and the translation's outputs.
    pub model: Option<Model>,
}

impl Program {
    pub fn view(&self, name: &str) -> usize {
        self.views
            .iter()
            .position(|v| v.name == name)
            .unwrap_or_else(|| panic!("{}: no view named {name}", self.hash))
    }
}

/// A case's inputs: each view's data, and a raw view's shift bytes before it.
pub struct Inputs {
    pub data: Vec<Vec<u8>>,
    pub pads: Vec<Vec<u8>>,
}

impl Inputs {
    pub fn dword(&self, view: usize, byte: usize) -> u32 {
        let d = &self.data[view];
        u32::from_le_bytes(d[byte..byte + 4].try_into().unwrap())
    }

    pub fn float(&self, view: usize, byte: usize) -> f32 {
        f32::from_bits(self.dword(view, byte))
    }

    pub fn set(&mut self, view: usize, byte: usize, value: u32) {
        self.data[view][byte..byte + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub fn setf(&mut self, view: usize, byte: usize, value: f32) {
        self.set(view, byte, value.to_bits());
    }

    /// The bytes the host buffer holds: the shift, then the data.
    fn host(&self, view: usize) -> Vec<u8> {
        let mut out = self.pads[view].clone();
        out.extend_from_slice(&self.data[view]);
        out
    }
}

/// One run's unordered views as the host holds them (a raw view's shift bytes first).
pub struct Outputs {
    pub host: Vec<Option<Vec<u8>>>,
    pub pads: Vec<usize>,
}

impl Outputs {
    /// The data of view `view` (without its shift bytes).
    pub fn data(&self, view: usize) -> &[u8] {
        &self.host[view].as_ref().expect("an unordered view")[self.pads[view]..]
    }

    pub fn dword(&self, view: usize, byte: usize) -> u32 {
        u32::from_le_bytes(self.data(view)[byte..byte + 4].try_into().unwrap())
    }
}

fn fill(bytes: &mut [u8], how: Fill, rng: &mut Rng) {
    for chunk in bytes.chunks_mut(4) {
        let word = match how {
            Fill::Zero => 0,
            Fill::Bits => rng.next_u32(),
            Fill::Floats(lo, hi) => rng.range(lo, hi).to_bits(),
        };
        chunk.copy_from_slice(&word.to_le_bytes()[..chunk.len()]);
    }
}

/// A case's inputs, the same for both runs.
pub fn inputs(prog: &Program, case: &Case) -> Inputs {
    let mut data = Vec::new();
    let mut pads = Vec::new();
    for (i, v) in prog.views.iter().enumerate() {
        let mut rng =
            Rng::new(case.seed.wrapping_mul(0x0000_0100_0000_01b3) ^ (i as u64 + 1).wrapping_mul(0x9e37_79b9));
        let mut bytes = vec![0u8; v.kind.bytes()];
        fill(&mut bytes, v.fill, &mut rng);
        let mut pad = vec![0u8; if v.kind.raw() { case.raw_shift as usize } else { 0 }];
        fill(&mut pad, Fill::Bits, &mut rng);
        data.push(bytes);
        pads.push(pad);
    }
    let mut made = Inputs { data, pads };
    for &(name, byte, value) in &case.set {
        made.set(prog.view(name), byte as usize, value);
    }
    if let Some(edit) = prog.edit {
        edit(prog, case, &mut made);
    }
    made
}

// ---------------------------------------------------------------------------------------------
// Programs and DXIL.

/// The console container of `hash`: `<hash>.cdxil` or `<hash>.bin` in `LARP_CONTAINERS` (a folder),
/// or the file `LARP_CONTAINERS` names. Title data: never in the repository.
pub fn container(hash: &str) -> Result<Vec<u8>, String> {
    let named = std::env::var_os("LARP_CONTAINERS").ok_or_else(|| {
        "LARP_CONTAINERS is not set: name the folder of the console containers (<hash>.cdxil or <hash>.bin, \
         as `larp translate` reads them; e.g. a copy made by LARP_SHADER_SAVE or extracted containers)"
            .to_owned()
    })?;
    let named = PathBuf::from(named);
    let path = if named.is_dir() {
        let cdxil = named.join(format!("{hash}.cdxil"));
        let bin = named.join(format!("{hash}.bin"));
        if cdxil.is_file() { cdxil } else if bin.is_file() { bin } else { cdxil }
    } else {
        named
    };
    let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let got = blake3::hash(&bytes).to_hex()[..16].to_owned();
    if got != hash {
        return Err(format!("{}: the container's hash is {got}, not {hash}", path.display()));
    }
    Ok(bytes)
}

/// Every table entry the console program reads must be described (else the harness would leave
/// it on slot 0); an entry described but not read is only said.
pub fn check_views(prog: &Program, bytes: &[u8]) -> Result<(), String> {
    let c = Container::parse(bytes).map_err(|e| e.to_string())?;
    let part = c.part(FourCC::DXIL).ok_or("no DXIL part")?;
    let programs = larp_shader::native_programs(part.data).map_err(|e| e.to_string())?;
    let cs = programs.iter().find(|p| p.stage == HwStage::Cs).ok_or("no compute program in the container")?;
    let mut missing = Vec::new();
    for u in &cs.used {
        if u.root != RootType::Table || u.kind == ResourceType::Sampler {
            continue;
        }
        let byte = u.table_offset_dwords * 4;
        let Some(v) = prog.views.iter().find(|v| v.table == u.slot && v.byte == byte) else {
            missing.push(format!(
                "{:?} at table {} byte {byte:#x} (stride {}, {} dwords)",
                u.kind, u.slot, u.stride, u.dwords
            ));
            continue;
        };
        // A buffer descriptor (4 dwords) holds a stride; the description's must be it.
        if let Kind::RawSrv { stride, .. } | Kind::RawUav { stride, .. } = v.kind
            && u.dwords == 4
            && stride != u.stride
        {
            missing.push(format!("view {}: stride {stride}, the console descriptor's {}", v.name, u.stride));
        }
        let uav = matches!(u.kind, ResourceType::Uav);
        if v.kind.uav() != uav && !matches!(v.kind, Kind::Constants { .. }) {
            missing.push(format!(
                "view {}: described {}, read as {:?}",
                v.name,
                if v.kind.uav() { "unordered" } else { "read-only" },
                u.kind
            ));
        }
    }
    for v in &prog.views {
        let read = cs
            .used
            .iter()
            .any(|u| u.root == RootType::Table && u.slot == v.table && u.table_offset_dwords * 4 == v.byte);
        if !read {
            eprintln!(
                "  note: view {} (table {} byte {:#x}) is not in the console program's list",
                v.name, v.table, v.byte
            );
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("{}: the description does not fit the console program: {}", prog.hash, missing.join("; ")))
    }
}

/// The interface of a translation, for the log.
pub fn describe(shader: &HostShader) -> String {
    let user: Vec<String> = shader
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect();
    format!(
        "DXIL {} bytes; user data {} dwords [{}]; root CBVs {:?} SRVs {:?} UAVs {:?}; immediate samplers {}; \
         LDS meetings {:?}; slot views {:?}",
        shader.dxil.len(),
        shader.user_data_dwords(),
        user.join(" "),
        shader.root_cbvs,
        shader.root_srvs,
        shader.root_uavs,
        shader.static_samplers.len(),
        shader.lds_meetings,
        shader.slot_views
    )
}

/// The program's translation by this tree, as the layer makes it on this host ([`Stand::new`]
/// set the host's switches).
pub fn translate(prog: &Program) -> Result<HostShader, String> {
    let bytes = container(prog.hash)?;
    check_views(prog, &bytes)?;
    let shader = emit::translate(&bytes).map_err(|e| format!("{}: does not translate: {e}", prog.hash))?;
    if shader.stage != HwStage::Cs {
        return Err(format!("{}: not a compute program ({:?})", prog.hash, shader.stage));
    }
    Ok(shader)
}

/// The compiler `apps/larp/build.rs` takes: `DXC`, else the newest of the Windows Kits, else
/// `dxc` on the path.
pub fn dxc() -> PathBuf {
    if let Some(named) = std::env::var_os("DXC").filter(|d| !d.is_empty()) {
        return named.into();
    }
    let kits = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut found: Vec<PathBuf> = std::fs::read_dir(kits)
        .into_iter()
        .flatten()
        .flatten()
        .map(|version| version.path().join("x64").join("dxc.exe"))
        .filter(|exe| exe.is_file())
        .collect();
    found.sort();
    found.pop().unwrap_or_else(|| "dxc".into())
}

/// Compiles a compute replacement as the build does (its flags, the 1,000,000-slot heap), with
/// `shaders/replace` on the include path so a copy elsewhere finds its includes.
pub fn compile(source: &Path, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(source).map_err(|e| format!("{}: {e}", source.display()))?;
    let layout = text
        .lines()
        .any(|line| line.trim_start().starts_with("#include") && line.contains("view_heap_layout.hlsli"));
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let compiler = dxc();
    let mut command = Command::new(&compiler);
    command.args([
        "-nologo",
        "-T",
        "cs_6_6",
        "-E",
        "main",
        "-HV",
        "2021",
        "-enable-16bit-types",
        "-O3",
        "-Qstrip_reflect",
        "-Qstrip_debug",
    ]);
    command.arg("-I").arg(repo().join("shaders").join("replace"));
    if layout {
        command.arg(format!("-DLARP_VIEW_HEAP_SIZE={HEAP_SIZE}u"));
    }
    let run = command
        .arg(source)
        .arg("-Fo")
        .arg(out)
        .output()
        .map_err(|e| format!("dxc ({}) did not start: {e}; name it in DXC", compiler.display()))?;
    if !run.status.success() {
        return Err(format!("{}:\n{}", source.display(), String::from_utf8_lossy(&run.stderr)));
    }
    Ok(())
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Our own scratch folder for compiled copies.
pub fn scratch() -> PathBuf {
    std::env::temp_dir().join("larp-replace-vs-translation")
}

/// The DXIL to set against the translation of `hash`, and where it came from:
/// - `LARP_REPLACE_DXIL`, a file (any DXIL with the translation's interface: a replacement
///   compiled elsewhere, or an older translation dumped by `LARP_EMIT_DUMP`);
/// - else `target/shader-replace[/intel]/<hash>.compute.dxil` as the build made it, if it is no
///   older than its source (the `intel/` build on an Intel card, as the layer takes it);
/// - else `shaders/replace/<hash>.compute.hlsl`, compiled here with the build's flags.
pub fn replacement(hash: &str, intel: bool) -> Result<(Vec<u8>, String), String> {
    if let Some(named) = std::env::var_os("LARP_REPLACE_DXIL").filter(|d| !d.is_empty()) {
        let path = PathBuf::from(named);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        return Ok((digested(bytes), path.display().to_string()));
    }
    let source = repo().join("shaders").join("replace").join(format!("{hash}.compute.hlsl"));
    let target = repo().join("target").join("shader-replace");
    let name = format!("{hash}.compute.dxil");
    let built = [intel.then(|| target.join("intel").join(&name)), Some(target.join(&name))]
        .into_iter()
        .flatten()
        .find(|p| p.is_file());
    if let Some(built) = built
        && (!source.is_file() || modified(&built) >= modified(&source))
    {
        let bytes = std::fs::read(&built).map_err(|e| format!("{}: {e}", built.display()))?;
        return Ok((digested(bytes), built.display().to_string()));
    }
    if source.is_file() {
        let out = scratch().join(&name);
        compile(&source, &out)?;
        let bytes = std::fs::read(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        return Ok((digested(bytes), format!("{} (compiled here into {})", source.display(), out.display())));
    }
    Err(format!(
        "no replacement for {hash}: neither {} nor {} (LARP_REPLACE_DXIL names another)",
        target.join(&name).display(),
        source.display()
    ))
}

/// The container with the digest D3D12 checks, set as the layer sets it when it is not.
pub fn digested(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() > 20 {
        let digest = emit::container_digest(&bytes);
        if bytes[4..20] != digest {
            bytes[4..20].copy_from_slice(&digest);
        }
    }
    bytes
}

// ---------------------------------------------------------------------------------------------
// The host.

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

pub struct Stand {
    pub host: Host,
    pub adapter: String,
    pub intel: bool,
    queue: ID3D12CommandQueue,
    heap: ID3D12DescriptorHeap,
    step: usize,
    fence: ID3D12Fence,
    value: Cell<u64>,
    _null: ID3D12Resource,
}

fn heap_props(kind: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }
}

fn buffer_desc(bytes: u64, uav: bool) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
        ..Default::default()
    }
}

fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    }
}

/// One view as made for a run.
struct Made {
    resource: Option<ID3D12Resource>,
    /// The state the dispatch reads it in.
    state: D3D12_RESOURCE_STATES,
    texture: bool,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    row_bytes: usize,
    depth: u32,
    upload_at: u64,
    back_at: u64,
}

impl Stand {
    /// The default adapter (WARP with `LARP_WARP=1`), and the translator's host switches as the
    /// layer sets them for it (`larp-gpu` `host.rs`): Intel by the vendor (`LARP_HOST_INTEL=0/1`
    /// says otherwise), the widest wave (`LARP_HOST_MAX_WAVE`), native 16-bit operations, and the
    /// heap's null slot and title end of the 1,000,000-slot layout.
    pub fn new() -> Result<Stand, String> {
        let host = Host::new()?;
        let d = &host.device;
        // SAFETY: plain D3D12/DXGI calls with valid out pointers; descriptions live through them.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(d.GetAdapterLuid()).map_err(err)?;
            let desc = adapter.GetDesc1().map_err(err)?;
            let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_owned();
            let mut intel = desc.VendorId == 0x8086;
            if let Ok(v) = std::env::var("LARP_HOST_INTEL") {
                intel = v.trim() == "1";
            }
            emit::set_host_intel(intel);
            let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            d.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
                .map_err(err)?;
            let wave = std::env::var("LARP_HOST_MAX_WAVE")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&w| w >= o1.WaveLaneCountMin && w <= o1.WaveLaneCountMax && w.is_power_of_two())
                .unwrap_or(o1.WaveLaneCountMax);
            emit::set_host_max_wave(wave);
            let mut o4 = D3D12_FEATURE_DATA_D3D12_OPTIONS4::default();
            let native16 = d
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS4, (&raw mut o4).cast(), size_of_val(&o4) as u32)
                .is_ok()
                && o4.Native16BitShaderOpsSupported.as_bool();
            emit::set_host_native_f16(native16);
            emit::set_view_heap_limit(NULL_SLOT);
            emit::set_view_title_limit(TITLE_LIMIT);
            assert_eq!(emit::heap_view_slot(), HEAP_VIEW, "the heap view's slot");
            let adapter = format!(
                "{name} (vendor {:#06x}; translated as Intel {intel}, waves of up to {wave} lanes of {}..{}, native 16-bit {native16})",
                desc.VendorId, o1.WaveLaneCountMin, o1.WaveLaneCountMax
            );
            let queue: ID3D12CommandQueue = d
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(err)?;
            let heap: ID3D12DescriptorHeap = d
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: HEAP_SIZE,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(err)?;
            let step = d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let fence: ID3D12Fence = d.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err)?;
            let mut null: Option<ID3D12Resource> = None;
            d.CreateCommittedResource(
                &heap_props(D3D12_HEAP_TYPE_DEFAULT),
                D3D12_HEAP_FLAG_NONE,
                &buffer_desc(256, false),
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut null,
            )
            .map_err(err)?;
            let null = null.ok_or("no buffer")?;
            let stand = Stand {
                host,
                adapter,
                intel,
                queue,
                heap,
                step,
                fence,
                value: Cell::new(0),
                _null: null.clone(),
            };
            // The null slots read zeros (nothing described indexes them).
            for slot in [NULL_SLOT, TITLE_LIMIT] {
                stand.raw_srv(&null, 64, slot);
            }
            Ok(stand)
        }
    }

    fn cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: the heap is live.
        let start = unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() };
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + slot as usize * self.step }
    }

    fn raw_srv(&self, r: &ID3D12Resource, bytes: usize, slot: u32) {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: (bytes / 4) as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a live resource and a slot of the heap.
        unsafe { self.host.device.CreateShaderResourceView(r, Some(&desc), self.cpu(slot)) };
    }

    fn buffer(
        &self,
        kind: D3D12_HEAP_TYPE,
        bytes: u64,
        uav: bool,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource, String> {
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation with live descriptions.
        unsafe {
            self.host.device.CreateCommittedResource(
                &heap_props(kind),
                D3D12_HEAP_FLAG_NONE,
                &buffer_desc(bytes, uav),
                state,
                None,
                &mut made,
            )
        }
        .map_err(err)?;
        made.ok_or_else(|| "no buffer".to_owned())
    }

    fn write(&self, upload: &ID3D12Resource, at: usize, bytes: &[u8]) -> Result<(), String> {
        let mut p = std::ptr::null_mut();
        // SAFETY: an upload buffer at least `at + bytes.len()` long, not in use by the card.
        unsafe {
            upload.Map(0, None, Some(&mut p)).map_err(err)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>().add(at), bytes.len());
            upload.Unmap(0, None);
        }
        Ok(())
    }

    /// One dispatch of `pso` (the translation's or the other DXIL's, under the translation's
    /// root signature `root`) on fresh resources holding `inputs`; the unordered views after it.
    pub fn run(
        &self,
        shader: &HostShader,
        root: &ID3D12RootSignature,
        pso: &ID3D12PipelineState,
        prog: &Program,
        case: &Case,
        inputs: &Inputs,
    ) -> Result<Outputs, String> {
        let d = &self.host.device;
        let n = prog.views.len();
        // Where constants lie in the heap view, if they do there.
        let mut heap_at = vec![None; n];
        let mut heap_bytes = 256usize;
        if case.constants_in_heap {
            for (i, v) in prog.views.iter().enumerate() {
                if let Kind::Constants { bytes } = v.kind {
                    heap_at[i] = Some(heap_bytes);
                    heap_bytes = (heap_bytes + bytes as usize).next_multiple_of(256) + 256;
                }
            }
        }
        // The upload buffer's layout: each view's bytes, then the heap view's.
        let mut made: Vec<Made> = Vec::with_capacity(n);
        let mut upload_bytes = 0u64;
        let mut back_bytes = 0u64;
        for (i, v) in prog.views.iter().enumerate() {
            let host_len = inputs.pads[i].len() + inputs.data[i].len();
            let mut m = Made {
                resource: None,
                state: if v.kind.uav() {
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                },
                texture: false,
                footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(),
                rows: 0,
                row_bytes: 0,
                depth: 1,
                upload_at: upload_bytes,
                back_at: back_bytes,
            };
            let texture = match v.kind {
                Kind::Tex2d { format, width, height, uav } => Some((format, [width, height, 1], false, uav)),
                Kind::Tex3d { format, width, height, depth, uav } => Some((format, [width, height, depth], true, uav)),
                _ => None,
            };
            if heap_at[i].is_some() {
                made.push(m);
                continue;
            }
            if let Some((format, [w, h, depth], three, uav)) = texture {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: if three {
                        D3D12_RESOURCE_DIMENSION_TEXTURE3D
                    } else {
                        D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    },
                    Width: u64::from(w),
                    Height: h,
                    DepthOrArraySize: depth as u16,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: if uav { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
                    ..Default::default()
                };
                let mut resource: Option<ID3D12Resource> = None;
                let mut total = 0u64;
                let mut rows = 0u32;
                let mut row_size = 0u64;
                // SAFETY: plain creation and a footprint query of one subresource.
                unsafe {
                    d.CreateCommittedResource(
                        &heap_props(D3D12_HEAP_TYPE_DEFAULT),
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut resource,
                    )
                    .map_err(|e| format!("view {}: {}", v.name, err(e)))?;
                    d.GetCopyableFootprints(
                        &desc,
                        0,
                        1,
                        0,
                        Some(&mut m.footprint),
                        Some(&mut rows),
                        Some(&mut row_size),
                        Some(&mut total),
                    );
                }
                m.resource = resource;
                m.texture = true;
                m.rows = rows;
                m.row_bytes = row_size as usize;
                m.depth = depth;
                upload_bytes = (upload_bytes + total).next_multiple_of(512);
                if uav {
                    back_bytes = (back_bytes + total).next_multiple_of(512);
                }
            } else {
                m.resource = Some(self.buffer(
                    D3D12_HEAP_TYPE_DEFAULT,
                    (host_len as u64).next_multiple_of(16),
                    true,
                    D3D12_RESOURCE_STATE_COMMON,
                )?);
                upload_bytes = (upload_bytes + host_len as u64).next_multiple_of(512);
                if v.kind.uav() {
                    back_bytes = (back_bytes + host_len as u64).next_multiple_of(512);
                }
            }
            made.push(m);
        }
        let heap_upload_at = upload_bytes;
        if case.constants_in_heap {
            upload_bytes += heap_bytes as u64;
        }
        let upload =
            self.buffer(D3D12_HEAP_TYPE_UPLOAD, upload_bytes.max(256), false, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let back = self.buffer(D3D12_HEAP_TYPE_READBACK, back_bytes.max(256), false, D3D12_RESOURCE_STATE_COPY_DEST)?;
        // The views' bytes into the upload buffer.
        for (i, m) in made.iter().enumerate() {
            if heap_at[i].is_some() {
                continue;
            }
            let host = inputs.host(i);
            if m.texture {
                let pitch = m.footprint.Footprint.RowPitch as usize;
                let mut laid = vec![0u8; pitch * m.rows as usize * m.depth as usize];
                for slice in 0..m.depth as usize {
                    for row in 0..m.rows as usize {
                        let from = (slice * m.rows as usize + row) * m.row_bytes;
                        let to = (slice * m.rows as usize + row) * pitch;
                        laid[to..to + m.row_bytes].copy_from_slice(&host[from..from + m.row_bytes]);
                    }
                }
                self.write(&upload, m.upload_at as usize, &laid)?;
            } else {
                self.write(&upload, m.upload_at as usize, &host)?;
            }
        }
        let title_memory = if case.constants_in_heap {
            let mut bytes = vec![0u8; heap_bytes];
            for (i, at) in heap_at.iter().enumerate() {
                if let Some(at) = *at {
                    bytes[at..at + inputs.data[i].len()].copy_from_slice(&inputs.data[i]);
                }
            }
            self.write(&upload, heap_upload_at as usize, &bytes)?;
            Some(self.buffer(D3D12_HEAP_TYPE_DEFAULT, heap_bytes as u64, false, D3D12_RESOURCE_STATE_COMMON)?)
        } else {
            None
        };
        // Views, lists, shifts and strides.
        let mut lists = vec![0u32; (TABLE_DWORDS * TABLES) as usize];
        let mut shifts: Vec<(u32, u32)> = Vec::new();
        let mut strides: Vec<(u32, u32)> = Vec::new();
        for (i, v) in prog.views.iter().enumerate() {
            assert_eq!(v.byte % 32, 0, "{}: view {} at a byte that is not a descriptor's", prog.hash, v.name);
            let slot = FIRST_SLOT + i as u32;
            let entry = (u32::from(v.table) * TABLE_DWORDS + v.byte / 32) as usize;
            let host_len = inputs.pads[i].len() + inputs.data[i].len();
            let handle = self.cpu(slot);
            // SAFETY: live resources and slots of the heap.
            unsafe {
                if let Some(at) = heap_at[i] {
                    lists[entry] = emit::CONSTANTS_IN_HEAP | (at as u32 >> 4);
                    continue;
                }
                let r = made[i].resource.as_ref().expect("made");
                lists[entry] = slot;
                match v.kind {
                    Kind::Constants { .. } => self.raw_srv(r, host_len.next_multiple_of(16), slot),
                    Kind::RawSrv { stride, .. } => {
                        lists[entry] |= (case.raw_shift / 4) << 28;
                        shifts.push((slot, case.raw_shift));
                        strides.push((slot, stride));
                        self.raw_srv(r, host_len.next_multiple_of(16), slot);
                    }
                    Kind::RawUav { stride, .. } => {
                        lists[entry] |= (case.raw_shift / 4) << 28;
                        shifts.push((slot, case.raw_shift));
                        strides.push((slot, stride));
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: DXGI_FORMAT_R32_TYPELESS,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV {
                                    NumElements: (host_len.next_multiple_of(16) / 4) as u32,
                                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                    ..Default::default()
                                },
                            },
                        };
                        d.CreateUnorderedAccessView(r, None::<&ID3D12Resource>, Some(&desc), handle);
                    }
                    Kind::TypedSrv { format, elements } => {
                        strides.push((slot, typed_stride(format)));
                        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    FirstElement: 0,
                                    NumElements: elements,
                                    ..Default::default()
                                },
                            },
                        };
                        d.CreateShaderResourceView(r, Some(&desc), handle);
                    }
                    Kind::TypedUav { format, elements } => {
                        strides.push((slot, typed_stride(format)));
                        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { NumElements: elements, ..Default::default() },
                            },
                        };
                        d.CreateUnorderedAccessView(r, None::<&ID3D12Resource>, Some(&desc), handle);
                    }
                    Kind::Tex2d { format, uav, .. } => {
                        if uav {
                            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                Format: format,
                                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Texture2D: D3D12_TEX2D_UAV::default(),
                                },
                            };
                            d.CreateUnorderedAccessView(r, None::<&ID3D12Resource>, Some(&desc), handle);
                        } else {
                            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                Format: format,
                                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                                },
                            };
                            d.CreateShaderResourceView(r, Some(&desc), handle);
                        }
                    }
                    Kind::Tex3d { format, depth, uav, .. } => {
                        if uav {
                            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                Format: format,
                                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE3D,
                                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                    Texture3D: D3D12_TEX3D_UAV { MipSlice: 0, FirstWSlice: 0, WSize: depth },
                                },
                            };
                            d.CreateUnorderedAccessView(r, None::<&ID3D12Resource>, Some(&desc), handle);
                        } else {
                            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                Format: format,
                                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE3D,
                                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                    Texture3D: D3D12_TEX3D_SRV { MipLevels: 1, ..Default::default() },
                                },
                            };
                            d.CreateShaderResourceView(r, Some(&desc), handle);
                        }
                    }
                }
            }
        }
        if let Some(memory) = &title_memory {
            self.raw_srv(memory, heap_bytes, HEAP_VIEW);
        }
        let list_buffer =
            self.buffer(D3D12_HEAP_TYPE_UPLOAD, lists.len() as u64 * 4, false, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        self.write(&list_buffer, 0, &words(&lists))?;
        // User data.
        let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        for u in &shader.user_data {
            ud[u.index as usize] = match u.root {
                RootType::Table => table_dword(u.slot),
                RootType::Constants => prog
                    .root_constants
                    .iter()
                    .find(|c| c.0 == u.slot && c.1 == u.dword)
                    .map_or(0, |c| c.2),
                RootType::Other(emit::USER_GROUP_BASE) | RootType::Other(emit::USER_ZERO) => 0,
                RootType::Other(emit::USER_VIEW_BIAS) => 0,
                RootType::Other(k) if k == emit::USER_VIEW_ADDRESS || k == emit::USER_VIEW_ADDRESS + 1 => 0,
                RootType::Other(emit::USER_MEMORY_BASE) => NULL_SLOT,
                RootType::ResourceHeap | RootType::SamplerHeap => 0,
                other => return Err(format!("user data dword {}: {other:?} is not made by the harness", u.index)),
            };
        }
        // Root views after the user data, by slot then kind, as `Host::root_signature_for`.
        let mut roots: Vec<(u8, u8)> = shader
            .root_cbvs
            .iter()
            .map(|&r| (r, 0))
            .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
            .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
            .collect();
        roots.sort_unstable();
        roots.dedup();
        let big = (emit::SLOT_STRIDES_COUNT as u64 * 4).max(u64::from(emit::MEMORY_PAGES) * 8);
        let needs_zeros = roots
            .iter()
            .any(|&(s, k)| k == 0 || (k == 1 && ![emit::SLOT_TABLES, emit::SLOT_SHIFTS, emit::SLOT_STRIDES].contains(&s)));
        let zeros = if needs_zeros {
            Some(self.buffer(D3D12_HEAP_TYPE_DEFAULT, big, false, D3D12_RESOURCE_STATE_COMMON)?)
        } else {
            None
        };
        let table_of = |pairs: &[(u32, u32)]| -> Result<ID3D12Resource, String> {
            let mut dwords = vec![0u32; emit::SLOT_STRIDES_COUNT as usize];
            for &(slot, value) in pairs {
                dwords[slot as usize] = value;
            }
            let b = self.buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                dwords.len() as u64 * 4,
                false,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?;
            self.write(&b, 0, &words(&dwords))?;
            Ok(b)
        };
        let shift_table = if roots.contains(&(emit::SLOT_SHIFTS, 1)) { Some(table_of(&shifts)?) } else { None };
        let stride_table = if roots.contains(&(emit::SLOT_STRIDES, 1)) { Some(table_of(&strides)?) } else { None };
        let mut scratch = Vec::new();
        // SAFETY: an open list on live objects; every resource lives until the fence is passed.
        unsafe {
            let allocator: ID3D12CommandAllocator =
                d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err)?;
            let list: ID3D12GraphicsCommandList =
                d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, pso).map_err(err)?;
            for (i, m) in made.iter().enumerate() {
                let Some(r) = &m.resource else { continue };
                if m.texture {
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&upload),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: m.upload_at, ..m.footprint },
                        },
                    };
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(r),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                } else {
                    let len = (inputs.pads[i].len() + inputs.data[i].len()) as u64;
                    list.ResourceBarrier(&[transition(r, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyBufferRegion(r, 0, &upload, m.upload_at, len);
                }
                list.ResourceBarrier(&[transition(r, D3D12_RESOURCE_STATE_COPY_DEST, m.state)]);
            }
            if let Some(memory) = &title_memory {
                list.ResourceBarrier(&[transition(memory, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyBufferRegion(memory, 0, &upload, heap_upload_at, heap_bytes as u64);
                list.ResourceBarrier(&[transition(
                    memory,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(root);
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            for (k, &(slot, kind)) in roots.iter().enumerate() {
                let param = 1 + k as u32;
                match (slot, kind) {
                    (emit::SLOT_TABLES, 1) => {
                        list.SetComputeRootShaderResourceView(param, list_buffer.GetGPUVirtualAddress())
                    }
                    (emit::SLOT_SHIFTS, 1) => list.SetComputeRootShaderResourceView(
                        param,
                        shift_table.as_ref().expect("made").GetGPUVirtualAddress(),
                    ),
                    (emit::SLOT_STRIDES, 1) => list.SetComputeRootShaderResourceView(
                        param,
                        stride_table.as_ref().expect("made").GetGPUVirtualAddress(),
                    ),
                    (_, 0) => list.SetComputeRootConstantBufferView(
                        param,
                        zeros.as_ref().expect("made").GetGPUVirtualAddress(),
                    ),
                    (_, 1) => list.SetComputeRootShaderResourceView(
                        param,
                        zeros.as_ref().expect("made").GetGPUVirtualAddress(),
                    ),
                    _ => {
                        let b = self.buffer(D3D12_HEAP_TYPE_DEFAULT, 1 << 16, true, D3D12_RESOURCE_STATE_COMMON)?;
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let [x, y, z] = case.groups;
            list.Dispatch(x, y, z);
            for (i, m) in made.iter().enumerate() {
                let (Some(r), true) = (&m.resource, prog.views[i].kind.uav()) else { continue };
                list.ResourceBarrier(&[transition(r, m.state, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                if m.texture {
                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&back),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: m.back_at, ..m.footprint },
                        },
                    };
                    let src = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(r),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                } else {
                    let len = (inputs.pads[i].len() + inputs.data[i].len()) as u64;
                    list.CopyBufferRegion(&back, m.back_at, r, 0, len);
                }
            }
            list.Close().map_err(err)?;
            self.queue.ExecuteCommandLists(&[Some(list.cast().map_err(err)?)]);
            let value = self.value.get() + 1;
            self.value.set(value);
            self.queue.Signal(&self.fence, value).map_err(err)?;
            let began = Instant::now();
            while self.fence.GetCompletedValue() < value {
                if let Err(e) = d.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {}", err(e)));
                }
                if began.elapsed() > Duration::from_secs(60) {
                    return Err("the dispatch did not complete in 60 s".to_owned());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            d.GetDeviceRemovedReason().map_err(|e| format!("device removed: {}", err(e)))?;
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(err)?;
            let all = std::slice::from_raw_parts(p.cast::<u8>(), back_bytes as usize);
            let mut host = Vec::with_capacity(n);
            for (i, m) in made.iter().enumerate() {
                if !prog.views[i].kind.uav() || m.resource.is_none() {
                    host.push(None);
                    continue;
                }
                let len = inputs.pads[i].len() + inputs.data[i].len();
                let at = m.back_at as usize;
                if m.texture {
                    let pitch = m.footprint.Footprint.RowPitch as usize;
                    let mut out = vec![0u8; len];
                    for slice in 0..m.depth as usize {
                        for row in 0..m.rows as usize {
                            let from = at + (slice * m.rows as usize + row) * pitch;
                            let to = (slice * m.rows as usize + row) * m.row_bytes;
                            out[to..to + m.row_bytes].copy_from_slice(&all[from..from + m.row_bytes]);
                        }
                    }
                    host.push(Some(out));
                } else {
                    host.push(Some(all[at..at + len].to_vec()));
                }
            }
            back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            drop(scratch);
            Ok(Outputs { host, pads: inputs.pads.iter().map(Vec::len).collect() })
        }
    }
}

fn typed_stride(format: DXGI_FORMAT) -> u32 {
    let bits = match integer_format(format) {
        Some(true) => emit::VIEW_INTEGER | emit::VIEW_SIGNED,
        Some(false) => emit::VIEW_INTEGER,
        None => 0,
    };
    texel_bytes(format) | bits
}

fn words(dwords: &[u32]) -> Vec<u8> {
    dwords.iter().flat_map(|w| w.to_le_bytes()).collect()
}

// ---------------------------------------------------------------------------------------------
// Comparison.

pub struct ViewReport {
    pub name: &'static str,
    /// Dwords the translation changed from the inputs.
    pub written: usize,
    /// Distinct values among them (1: the view was only cleared).
    pub distinct: usize,
    pub dwords: usize,
    /// Dwords where the two differ and the model does not allow the other's value.
    pub differing: usize,
    /// Dwords where they differ and the other's value is the console's (`Program::model`).
    pub tolerated: usize,
    pub first: Vec<String>,
}

pub struct CaseReport {
    pub name: String,
    pub views: Vec<ViewReport>,
    /// The model's places: how many, where the translation gives the model's value, where the
    /// other does.
    pub model: Option<(usize, usize, usize)>,
    /// The first places where the translation does not give the model's value.
    pub model_misses: Vec<String>,
}

impl CaseReport {
    pub fn failed(&self) -> bool {
        self.views.iter().any(|v| v.differing > 0)
    }
}

pub fn compare(prog: &Program, case: &Case, inputs: &Inputs, a: &Outputs, b: &Outputs) -> CaseReport {
    let expected = prog.model.map(|model| model(prog, case, inputs, a));
    let mut allowed: std::collections::HashMap<(usize, usize), Vec<u32>> = std::collections::HashMap::new();
    if let Some(e) = &expected {
        for x in e {
            allowed.entry((x.view, x.dword)).or_default().push(x.value);
        }
    }
    let mut views = Vec::new();
    for (i, v) in prog.views.iter().enumerate() {
        let (Some(ha), Some(hb)) = (&a.host[i], &b.host[i]) else { continue };
        let initial = inputs.host(i);
        let pad = a.pads[i];
        let word = |bytes: &[u8], k: usize| u32::from_le_bytes(bytes[4 * k..4 * k + 4].try_into().unwrap());
        let count = ha.len() / 4;
        let mut report = ViewReport {
            name: v.name,
            written: 0,
            distinct: 0,
            dwords: count,
            differing: 0,
            tolerated: 0,
            first: Vec::new(),
        };
        let mut values = std::collections::HashSet::new();
        for k in 0..count {
            let (wa, wb) = (word(ha, k), word(hb, k));
            if wa != word(&initial, k) {
                report.written += 1;
                values.insert(wa);
            }
            if wa == wb {
                continue;
            }
            let at = if 4 * k < pad { format!("shift byte {}", 4 * k) } else { v.kind.locate(k - pad / 4) };
            let model = (4 * k >= pad).then(|| allowed.get(&(i, k - pad / 4))).flatten();
            if model.is_some_and(|m| m.contains(&wb)) {
                report.tolerated += 1;
                if report.first.len() < 4 && report.differing == 0 {
                    report.first.push(format!("{at}: translation {wa:#010x}, other {wb:#010x} = the console's (model)"));
                }
                continue;
            }
            report.differing += 1;
            if report.first.len() < 8 {
                let model = model.map_or(String::new(), |m| {
                    let m: Vec<String> = m.iter().map(|v| format!("{v:#010x}")).collect();
                    format!(", console's (model) {}", m.join(" or "))
                });
                report.first.push(format!(
                    "{at}: translation {wa:#010x} ({:e}), other {wb:#010x} ({:e}){model}",
                    f32::from_bits(wa),
                    f32::from_bits(wb)
                ));
            }
        }
        report.distinct = values.len();
        views.push(report);
    }
    // Per dword the model names (any of its values).
    let mut places: Vec<(usize, usize)> = allowed.keys().copied().collect();
    places.sort_unstable();
    let fits = |o: &Outputs, p: &(usize, usize)| allowed[p].contains(&o.dword(p.0, 4 * p.1));
    let model = expected.as_ref().map(|_| {
        (places.len(), places.iter().filter(|p| fits(a, p)).count(), places.iter().filter(|p| fits(b, p)).count())
    });
    let model_misses = places
        .iter()
        .filter(|p| !fits(a, p))
        .take(4)
        .map(|p| {
            let v = &prog.views[p.0];
            let m: Vec<String> = allowed[p].iter().map(|x| format!("{x:#010x}")).collect();
            format!("{} {}: translation {:#010x}, model {}", v.name, v.kind.locate(p.1), a.dword(p.0, 4 * p.1), m.join(" or "))
        })
        .collect();
    CaseReport { name: case.name.clone(), views, model, model_misses }
}

/// Every case of `prog` with the translation and `other` (its label `label`).
pub fn check(
    stand: &Stand,
    prog: &Program,
    shader: &HostShader,
    other: &[u8],
    label: &str,
) -> Result<Vec<CaseReport>, String> {
    let root = stand.host.root_signature_for(&[(shader, D3D12_SHADER_VISIBILITY_ALL)])?;
    let translated = stand
        .host
        .compute_pipeline_with(&root, &shader.dxil)
        .map_err(|e| format!("{}: the translation's pipeline was refused: {e}", prog.hash))?;
    let theirs = stand.host.compute_pipeline_with(&root, other).map_err(|e| {
        format!(
            "{}: {label}: refused under the translation's root signature (set LARP_D3D12_DEBUG for why): {e}",
            prog.hash
        )
    })?;
    let dump = std::env::var_os("LARP_DUMP_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    if let Some(dir) = &dump {
        let dir = dir.join(prog.hash);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for (name, bytes) in [("translation.dxil", &shader.dxil[..]), ("other.dxil", other)] {
            std::fs::write(dir.join(name), bytes).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }
    let mut reports = Vec::new();
    for (n, case) in prog.cases.iter().enumerate() {
        let inputs = inputs(prog, case);
        let a = stand
            .run(shader, &root, &translated, prog, case, &inputs)
            .map_err(|e| format!("{} {}: translation: {e}", prog.hash, case.name))?;
        let b = stand
            .run(shader, &root, &theirs, prog, case, &inputs)
            .map_err(|e| format!("{} {}: {label}: {e}", prog.hash, case.name))?;
        if let Some(dir) = &dump {
            dump_case(&dir.join(prog.hash).join(n.to_string()), prog, &inputs, &a, &b)?;
        }
        reports.push(compare(prog, case, &inputs, &a, &b));
    }
    Ok(reports)
}

/// `LARP_DUMP_DIR`: the two programs as `<hash>/translation.dxil` and `<hash>/other.dxil`; and
/// per case (folder `<hash>/<case number>`), view `v`'s input data as
/// `in-<v>.bin` and, for an unordered view, the data each run left as `translation-<v>.bin` and
/// `other-<v>.bin` (without a raw view's shift bytes), for a look outside the harness.
fn dump_case(dir: &Path, prog: &Program, inputs: &Inputs, a: &Outputs, b: &Outputs) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = |name: String, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
    };
    for v in 0..prog.views.len() {
        write(format!("in-{v}.bin"), &inputs.data[v])?;
        if a.host[v].is_some() {
            write(format!("translation-{v}.bin"), a.data(v))?;
            write(format!("other-{v}.bin"), b.data(v))?;
        }
    }
    Ok(())
}

/// The reports as lines; whether any case failed.
pub fn print(prog: &Program, label: &str, reports: &[CaseReport]) -> bool {
    eprintln!("{} ({}) against {label}:", prog.hash, prog.what);
    let mut failed = false;
    for r in reports {
        let verdict = if r.failed() { "DIFFERS" } else { "same" };
        failed |= r.failed();
        let views: Vec<String> = r
            .views
            .iter()
            .map(|v| {
                let mut s = format!("{} {}/{} written ({} values)", v.name, v.written, v.dwords, v.distinct);
                if v.differing > 0 {
                    s += &format!(", {} differ", v.differing);
                }
                if v.tolerated > 0 {
                    s += &format!(", {} differ as the console allows", v.tolerated);
                }
                s
            })
            .collect();
        let model = r.model.map_or(String::new(), |(n, a, b)| {
            format!("; console model: translation agrees at {a}/{n}, other at {b}/{n}")
        });
        eprintln!("  [{verdict}] {}: {}{model}", r.name, views.join("; "));
        for v in &r.views {
            for line in &v.first {
                eprintln!("      {}: {line}", v.name);
            }
        }
        for line in &r.model_misses {
            eprintln!("      the translation is not the console model at {line}");
        }
    }
    failed
}
