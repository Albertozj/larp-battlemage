//! A mesh pipeline is never left bound behind its own draws on an Intel
//! card under Windows. By MaxiMaster3557's cnf-larp-arc-b580 (`dbcc799f`,
//! `ed0a635e`), the Arc B580 hung (`DXGI_ERROR_DEVICE_HUNG`, page fault in the
//! driver's `0x8000...` address range) whenever a mesh pipeline stayed bound
//! on a list while copies, clears, dispatches, barriers, another mesh
//! pipeline, or list close were recorded after it (#2246).
//!
//! So a list that has a mesh pipeline bound gets a plain vertex pipeline (the
//! rest pipeline) before other work is recorded into it (`HostList::leave_mesh`
//! and `HostList::guard`). A run of identical mesh dispatches with nothing
//! recorded between them keeps its one bind (`LARP_MESH_RUN`).
//!
//! `LARP_MESH_REST`:
//! - `off` / `0`: never
//! - `bind` / `1` / `on`: bind the rest pipeline and its empty root signature
//! - `draw` / `2`: bind it and draw one clipped point (for drivers that only take in a pipeline at a draw)
//! - `pso` / `pipeline`: bind the rest pipeline alone, leaving the title's graphics root signature
//! - `sig` / `same` / `signature`: bind a rest pipeline compiled with the bound graphics root signature
//!
//! Default: `sig` on an Intel card under Windows (`crate::host::is_intel`),
//! `off` on every other host, where a list never notes a mesh bind and nothing
//! here is recorded.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_POINTLIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{Interface, s};

/// Since the last frame line: mesh pipelines bound on host lists, rest
/// pipelines bound, and rest draws ([`line`]).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Additional telemetry: rests taken by `HostList::guard`, mesh draws that kept
/// the pipeline bound before them (`LARP_MESH_RUN`), kept draws that repinned
/// after a preparation rest, and per-root-signature rest pipelines created.
static MORE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const GUARDED: usize = 0;
const KEPT: usize = 1;
const REPINNED: usize = 2;
const SIG_MADE: usize = 3;

/// A mesh pipeline was bound on a host list.
pub(crate) fn note_mesh_bind() {
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
}

/// The command-list guard took a rest (`HostList::guard`).
pub(crate) fn note_guarded() {
    MORE[GUARDED].fetch_add(1, Ordering::Relaxed);
}

/// A mesh draw kept the pipeline bound before it (`LARP_MESH_RUN`).
pub(crate) fn note_kept() {
    MORE[KEPT].fetch_add(1, Ordering::Relaxed);
}

/// A kept mesh draw bound its pipeline again after a rest taken during preparation.
pub(crate) fn note_repinned() {
    MORE[REPINNED].fetch_add(1, Ordering::Relaxed);
}

/// Logs per-frame mesh and rest bind counts alongside the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [mesh, rests, draws] = [0, 1, 2].map(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    let [guarded, kept, repinned] = [GUARDED, KEPT, REPINNED].map(|i| MORE[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if mode() != Mode::Off && mesh + rests > 0.0 {
        tracing::info!(
            "mesh pipelines per frame (LARP_MESH_REST={:?}): {mesh:.1} bound, {rests:.1} rest pipelines bound ({draws:.1} with a draw); {guarded:.1} guarded; LARP_MESH_RUN={}: {kept:.1} kept, {repinned:.1} repinned; {} sig rest pipelines made",
            mode(),
            run(),
            MORE[SIG_MADE].load(Ordering::Relaxed),
        );
    }
}

/// What [`record`] does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    Bind,
    Draw,
    /// Bind the rest pipeline alone, leaving the graphics root signature intact.
    Pso,
    /// Bind a rest pipeline compiled with the currently bound graphics root signature.
    Sig,
}

fn mode_for(value: Option<&str>, is_intel: bool) -> Mode {
    match value.map(str::trim) {
        Some("off" | "0") => Mode::Off,
        Some("bind" | "1" | "on") => Mode::Bind,
        Some("draw" | "2") => Mode::Draw,
        Some("pso" | "pipeline") => Mode::Pso,
        Some("sig" | "same" | "signature") => Mode::Sig,
        _ if is_intel => Mode::Sig,
        _ => Mode::Off,
    }
}

/// [`Mode`], from `LARP_MESH_REST` or the host GPU vendor. Asked first when a list binds a
/// mesh pipeline, so after the host device is made.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let env = std::env::var("LARP_MESH_REST").ok();
        let mode = mode_for(env.as_deref(), crate::host::is_intel());
        if mode != Mode::Off {
            tracing::info!(?mode, "mesh pipelines are unbound before other work (LARP_MESH_REST)");
        }
        mode
    })
}

/// Whether a rest of `mode` leaves the title's graphics root signature bound.
fn keeps_root(mode: Mode) -> bool {
    matches!(mode, Mode::Pso | Mode::Sig)
}

/// `LARP_MESH_GUARD`: whether `HostList::guard` rests before non-draw-state
/// commands recorded behind a mesh pipeline that drew. On unless `0`.
pub(crate) fn guard_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_MESH_GUARD").ok().as_deref().map(str::trim) != Some("0");
        if !on {
            tracing::warn!("LARP_MESH_GUARD=0: command-list guard behind drawn mesh pipelines is disabled");
        }
        on
    })
}

fn run_asked(value: Option<&str>, is_intel: bool) -> bool {
    match value.map(str::trim) {
        Some("1" | "on") => true,
        Some(_) => false,
        None => is_intel,
    }
}

#[cfg(test)]
fn run_for(value: Option<&str>, is_intel: bool, mode: Mode) -> bool {
    run_asked(value, is_intel) && keeps_root(mode)
}

/// `LARP_MESH_RUN`: a run of mesh draws of the same pipeline keeps it bound
/// until non-draw-state work or another pipeline intervenes. Only active when
/// the rest mode preserves the graphics root signature (`pso` or `sig`).
/// Default: `true` on an Intel card under Windows (`crate::host::is_intel`), `false` elsewhere.
pub(crate) fn run() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let asked = *ON.get_or_init(|| {
        let on = run_asked(std::env::var("LARP_MESH_RUN").ok().as_deref(), crate::host::is_intel());
        if on {
            tracing::info!(
                mode = ?mode(),
                "LARP_MESH_RUN: consecutive mesh draws of one pipeline keep it bound (requires LARP_MESH_REST=pso or sig)"
            );
        }
        on
    });
    asked && keeps_root(mode())
}

fn kept_units_for(value: Option<&str>, is_intel: bool) -> u32 {
    let default = if is_intel { 4 } else { 12 };
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map_or(default, |units| units.clamp(4, 256))
}

/// Units charged toward `LARP_LIST_CUT` for a mesh draw that kept its pipeline
/// bound (`LARP_LIST_CUT_MESH_KEPT`, clamped `4..=256`; default `4` on Intel,
/// `12` elsewhere). Paired with Intel's `LARP_LIST_CUT=192`, `kept=4` keeps
/// kept mesh draws compact inside Intel's first 64 KiB command-memory piece
/// while `maybe_cut_before_mesh` prevents exceeding `effective_cut_limit` (`168`).
pub(crate) fn kept_units() -> u32 {
    static UNITS: OnceLock<u32> = OnceLock::new();
    *UNITS.get_or_init(|| {
        kept_units_for(std::env::var("LARP_LIST_CUT_MESH_KEPT").ok().as_deref(), crate::host::is_intel())
    })
}

/// A vertex shader alone, with an empty root signature; its one point is
/// outside the clip volume.
const SOURCE: &str = r#"
[RootSignature("")]
float4 vs(uint id : SV_VertexID) : SV_Position { return float4(2, 2, 2, 1); }
"#;

/// The same vertex shader without an embedded root signature, for [`Mode::Sig`]
/// rest pipelines compiled against a title's bound graphics root signature.
const SOURCE_PLAIN: &str = r#"
float4 vs(uint id : SV_VertexID) : SV_Position { return float4(2, 2, 2, 1); }
"#;

/// The rest pipeline and its root signature.
pub(crate) struct Rest {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Rest {}
// SAFETY: as above.
unsafe impl Sync for Rest {}

/// The rest pipeline, made on first use; `None` if it cannot be made.
pub(crate) fn rest() -> Option<&'static Rest> {
    static REST: OnceLock<Option<Rest>> = OnceLock::new();
    REST.get_or_init(|| {
        let made = crate::host::host()
            .ok_or_else(windows::core::Error::empty)
            .and_then(|h| make(&h.device));
        match made {
            Ok(rest) => Some(rest),
            Err(e) => {
                tracing::warn!(error = %e, "no rest pipeline: mesh pipelines stay bound");
                None
            }
        }
    })
    .as_ref()
}

/// # Safety
/// `root` and `vs` must outlive the returned description's use.
unsafe fn pipeline_desc(root: &ID3D12RootSignature, vs: &ID3DBlob) -> D3D12_GRAPHICS_PIPELINE_STATE_DESC {
    // SAFETY: caller guarantees `root` and `vs` outlive the descriptor.
    unsafe {
        D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs.GetBufferPointer(),
                BytecodeLength: vs.GetBufferSize(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
            NumRenderTargets: 0,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        }
    }
}

fn make(device: &ID3D12Device) -> windows::core::Result<Rest> {
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the calls; the blob's bytes
    // live while it does.
    unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("mesh_rest"),
            None,
            None,
            s!("vs"),
            s!("vs_5_1"),
            0,
            0,
            &mut code,
            None,
        )?;
        let vs = code.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(vs.GetBufferPointer().cast::<u8>(), vs.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
        let desc = pipeline_desc(&root, &vs);
        let pso = device.CreateGraphicsPipelineState(&desc)?;
        Ok(Rest { root, pso })
    }
}

/// Compiles a [`Mode::Sig`] rest pipeline matching `root`; the vertex shader
/// blob is compiled once.
pub(crate) fn make_for(device: &ID3D12Device, root: &ID3D12RootSignature) -> windows::core::Result<ID3D12PipelineState> {
    struct Code(ID3DBlob);
    // SAFETY: an `ID3DBlob` is an immutable byte buffer once created.
    unsafe impl Send for Code {}
    // SAFETY: as above.
    unsafe impl Sync for Code {}
    static CODE: OnceLock<Option<Code>> = OnceLock::new();
    let code = CODE.get_or_init(|| {
        let mut code: Option<ID3DBlob> = None;
        // SAFETY: source and names live through the call.
        let made = unsafe {
            D3DCompile(
                SOURCE_PLAIN.as_ptr().cast(),
                SOURCE_PLAIN.len(),
                s!("mesh_rest_sig"),
                None,
                None,
                s!("vs"),
                s!("vs_5_1"),
                0,
                0,
                &mut code,
                None,
            )
        };
        made.ok().and(code).map(Code)
    });
    let vs = &code.as_ref().ok_or_else(windows::core::Error::empty)?.0;
    // SAFETY: `root` and `vs` outlive `CreateGraphicsPipelineState`.
    unsafe {
        let desc = pipeline_desc(root, vs);
        device.CreateGraphicsPipelineState(&desc)
    }
}

/// Returns the cached [`Mode::Sig`] rest pipeline compiled for `root` (a live
/// `ID3D12RootSignature` pointer kept alive by the caller's list).
fn sig_rest(root: usize) -> Option<&'static ID3D12PipelineState> {
    if root == 0 {
        return None;
    }
    struct Made {
        _root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
    }
    // SAFETY: D3D12 objects are free-threaded.
    unsafe impl Send for Made {}
    // SAFETY: as above.
    unsafe impl Sync for Made {}
    static MADE: RwLock<Option<HashMap<usize, Option<&'static Made>>>> = RwLock::new(None);
    thread_local! {
        static LAST: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    }
    let (last, made) = LAST.get();
    if last == root && made != 0 {
        // SAFETY: leaked `Made` lives for the process.
        return Some(unsafe { &(*(made as *const Made)).pso });
    }
    let known = MADE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&root).copied());
    let made = match known {
        Some(made) => made,
        None => {
            let mut all = MADE.write().unwrap_or_else(|e| e.into_inner());
            let all = all.get_or_insert_with(HashMap::new);
            *all.entry(root).or_insert_with(|| {
                let raw = root as *mut std::ffi::c_void;
                // SAFETY: address of a live root signature held by the caller's list.
                let signature = unsafe { ID3D12RootSignature::from_raw_borrowed(&raw) }?.clone();
                let made = crate::host::host()
                    .ok_or_else(windows::core::Error::empty)
                    .and_then(|h| make_for(&h.device, &signature));
                match made {
                    Ok(pso) => {
                        MORE[SIG_MADE].fetch_add(1, Ordering::Relaxed);
                        Some(&*Box::leak(Box::new(Made { _root: signature, pso })))
                    }
                    Err(e) => {
                        static ONCE: std::sync::Once = std::sync::Once::new();
                        ONCE.call_once(|| {
                            tracing::warn!(
                                error = %e,
                                "no rest pipeline for a title root signature: falling back to empty-root rest PSO"
                            )
                        });
                        None
                    }
                }
            })
        }
    };
    let made = made?;
    LAST.set((root, std::ptr::from_ref(made) as usize));
    Some(&made.pso)
}

/// Records the rest pipeline into `list` (and with [`Mode::Draw`] its clipped
/// point). `root` is the currently bound graphics root signature pointer (or `0`
/// if unknown). When `keep_root` is `true` (a `LARP_MESH_RUN` draw is being
/// prepared), `Bind`/`Draw` upgrades to `Sig` so the graphics root signature is
/// preserved.
///
/// Returns `Some(true)` if the graphics root signature was replaced, `Some(false)`
/// if it was preserved, or `None` if nothing was recorded.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, root: usize, keep_root: bool) -> Option<bool> {
    let mode = match mode() {
        Mode::Off => return None,
        Mode::Bind | Mode::Draw if keep_root => Mode::Sig,
        mode => mode,
    };
    let sig = (mode == Mode::Sig).then(|| sig_rest(root)).flatten();
    let rest = rest()?;
    // SAFETY: an open list and live objects.
    let root_replaced = match (mode, sig) {
        (Mode::Sig, Some(pso)) => {
            unsafe { list.SetPipelineState(pso) };
            false
        }
        (Mode::Pso, _) => {
            unsafe { list.SetPipelineState(&rest.pso) };
            false
        }
        _ => {
            // `Mode::Bind`, `Mode::Draw`, or `Mode::Sig` when per-signature rest PSO failed:
            // bind the empty root signature alongside `&rest.pso` so the root signature matches.
            unsafe {
                list.SetGraphicsRootSignature(&rest.root);
                list.SetPipelineState(&rest.pso);
            }
            true
        }
    };
    if mode == Mode::Draw {
        // SAFETY: an open list with `&rest.pso` and `&rest.root` bound.
        unsafe {
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
            list.DrawInstanced(1, 1, 0, 0);
        }
    }
    COUNTS[1].fetch_add(1, Ordering::Relaxed);
    if mode == Mode::Draw {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
    }
    Some(root_replaced)
}

/// `LARP_MESH_FENCE=1`: emit an empty UAV barrier after every rest transition
/// and leave the mesh pipeline after every mesh dispatch/indirect.
pub(crate) fn fenced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = mode() != Mode::Off && std::env::var("LARP_MESH_FENCE").as_deref() == Ok("1");
        if on {
            tracing::warn!("LARP_MESH_FENCE: a UAV barrier follows every mesh draw");
        }
        on
    })
}

/// `LARP_MESH_REST_DIRECT=1`: leave the mesh pipeline immediately after every
/// mesh dispatch/indirect (not just on pipeline/work transitions).
pub(crate) fn rest_direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = mode() != Mode::Off && std::env::var("LARP_MESH_REST_DIRECT").as_deref() == Ok("1");
        if on {
            tracing::info!("LARP_MESH_REST_DIRECT: the rest pipeline follows every mesh draw");
        }
        on
    })
}

/// The barrier of [`fenced`], recorded after the rest pipeline.
pub(crate) fn fence(list: &ID3D12GraphicsCommandList) {
    if !fenced() {
        return;
    }
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; a UAV barrier naming no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_units_clamped_and_defaulted() {
        assert_eq!(kept_units_for(None, false), 12);
        assert_eq!(kept_units_for(None, true), 4);
        assert_eq!(kept_units_for(Some("8"), false), 8);
        assert_eq!(kept_units_for(Some(" 16 "), true), 16);
        assert_eq!(kept_units_for(Some("1"), false), 4);
        assert_eq!(kept_units_for(Some("2"), true), 4);
        assert_eq!(kept_units_for(Some("999"), false), 256);
        assert_eq!(kept_units_for(Some("bad"), false), 12);
        assert_eq!(kept_units_for(Some("bad"), true), 4);
    }

    #[test]
    fn keeps_root_only_for_pso_and_sig() {
        assert!(keeps_root(Mode::Pso));
        assert!(keeps_root(Mode::Sig));
        assert!(!keeps_root(Mode::Bind));
        assert!(!keeps_root(Mode::Draw));
        assert!(!keeps_root(Mode::Off));
    }

    #[test]
    fn mode_for_defaults_and_overrides() {
        assert_eq!(mode_for(None, false), Mode::Off);
        assert_eq!(mode_for(None, true), Mode::Sig);
        assert_eq!(mode_for(Some("off"), true), Mode::Off);
        assert_eq!(mode_for(Some("0"), true), Mode::Off);
        assert_eq!(mode_for(Some("bind"), false), Mode::Bind);
        assert_eq!(mode_for(Some("1"), false), Mode::Bind);
        assert_eq!(mode_for(Some("on"), false), Mode::Bind);
        assert_eq!(mode_for(Some("draw"), false), Mode::Draw);
        assert_eq!(mode_for(Some("2"), false), Mode::Draw);
        assert_eq!(mode_for(Some("pso"), false), Mode::Pso);
        assert_eq!(mode_for(Some("pipeline"), false), Mode::Pso);
        assert_eq!(mode_for(Some("sig"), false), Mode::Sig);
        assert_eq!(mode_for(Some("same"), false), Mode::Sig);
        assert_eq!(mode_for(Some("signature"), false), Mode::Sig);
    }

    #[test]
    fn run_defaults_and_overrides() {
        assert!(run_for(None, true, Mode::Sig));
        assert!(run_for(None, true, Mode::Pso));
        assert!(!run_for(None, true, Mode::Bind));
        assert!(!run_for(None, true, Mode::Draw));
        assert!(!run_for(None, true, Mode::Off));
        assert!(!run_for(None, false, Mode::Sig));
        assert!(!run_for(Some("0"), true, Mode::Sig));
        assert!(run_for(Some("1"), false, Mode::Sig));
        assert!(run_for(Some("on"), false, Mode::Pso));
        assert!(!run_for(Some("1"), false, Mode::Bind));
    }
}
