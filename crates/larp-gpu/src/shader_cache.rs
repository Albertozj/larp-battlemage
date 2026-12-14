//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`larp_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `larp-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use larp_pipeline::{Cache, Converter};
use larp_shader::emit::{HostShader, StaticSampler, UserData};
use larp_shader::resource::RootIndexedView;
use larp_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`larp_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding), of
/// and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes, and every
/// `LARP_` switch a translation reads, `larp_shader::SWITCHES`).
fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        build_for(
            larp_shader::emit::intel_forms(),
            larp_shader::emit::host_amd_windows(),
        )
    })
}

fn build_for(intel_forms: u32, host_amd_windows: bool) -> [u8; 32] {
    let limit = larp_shader::emit::loop_limit();
    if limit != larp_shader::emit::DEFAULT_LOOP_LIMIT {
        tracing::info!(
            limit,
            "LARP_SHADER_LOOP_LIMIT: translated loops stop sooner"
        );
    }
    let mut hash = blake3::Hasher::new();
    for source in larp_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
        hash.update(&(source.len() as u64).to_le_bytes());
        hash.update(source.as_bytes());
    }
    hash.update(&limit.to_le_bytes());
    // So are the view heap's null slot (it differs by host GPU) and the
    // null slot that ends the title's slots there (it follows from the
    // host's own regions, `descriptor/host.rs`): a translation cached
    // with another clamp must not be served.
    crate::descriptor::host::probe_view_limit();
    hash.update(&larp_shader::emit::view_heap_limit().to_le_bytes());
    hash.update(&larp_shader::emit::view_title_limit().to_le_bytes());
    // And whether the host runs waves of 32 (wave64 programs are made
    // for them then), whether AMD BVH atomic fences are active, and the
    // switches whose default differs under Wine (`LARP_LOOP_EXIT`,
    // `LARP_JOIN_EDGES`): their names in `SWITCHES` below see only what
    // the environment says. And the NVIDIA float forms (`LARP_HOST_FLOAT`),
    // which are 0 on any other host.
    hash.update(&[
        u8::from(larp_shader::emit::host_uses_wave32()),
        u8::from(larp_shader::emit::bvh_fences_enabled()),
        u8::from(larp_shader::emit::heap_first_lane_enabled()),
        u8::from(larp_shader::emit::coherent_views_enabled()),
        u8::from(larp_shader::emit::loop_exit()),
        u8::from(larp_shader::emit::join_edges()),
    ]);
    hash.update(&larp_shader::emit::host_float_bits().to_le_bytes());
    // And whether the host is NVIDIA's, whose graphics stages read user
    // data at rows the driver cannot know (`larp_shader::emit::USER_ZERO`).
    hash.update(&[u8::from(larp_shader::emit::host_nvidia())]);
    // So are the switches a translation reads: without them here a
    // run with a translator switch set is served the translations an
    // earlier run of the same executable cached with the switch unset.
    for name in larp_shader::SWITCHES {
        hash.update(name.as_bytes());
        hash.update(b"=");
        if let Some(value) = std::env::var_os(name) {
            hash.update(value.as_encoded_bytes());
        }
        hash.update(&[0]);
    }
    // And `LARP_NO_LIVE_QUADS` as it comes out on this host, an AMD card's default
    // included (the host device is made by now, as for the fences above): nothing when
    // it takes no program, so the keys of other hosts stay as they were.
    if let Some(value) = larp_shader::emit::no_live_quads_key() {
        hash.update(b"LARP_NO_LIVE_QUADS=");
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
    // And the forms for an Intel card under Windows (`larp_shader::emit::intel_forms`:
    // the host's default and what their variables ask), as `LARP_NO_LIVE_QUADS` above:
    // nothing where none is on, so the keys of other hosts stay as they were.
    if intel_forms != 0 {
        hash.update(b"INTEL_FORMS=");
        hash.update(&intel_forms.to_le_bytes());
        hash.update(&[0]);
    }
    // Windows-AMD-only translation gate (e.g. `Lower::split_join` keeping
    // descriptor joins per-lane on `amdxc64`): omit completely when false so
    // NVIDIA, Intel, and Wine/Proton cache keys stay byte-identical.
    if host_amd_windows {
        hash.update(b"HOST_AMD_WINDOWS=1\0");
    }
    // And which clean-up passes ran over the translated code.
    hash.update(&larp_shader::emit::shader_opt().to_le_bytes());
    *hash.finalize().as_bytes()
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`larp_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| larp_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            larp_shader::emit::host_uses_wave32(),
            larp_shader::emit::differs_by_diagnostics(container),
            &larp_shader::emit::rules_for(container),
            container,
            translate,
        ),
        None => translate(container),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts.
        2
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = larp_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`larp_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`larp_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = larp_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
    })
}

#[cfg(test)]
#[path = "../../larp-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use larp_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("larp-shader-scoped-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let got = cached(&cache, "shader.dxil", &build_digest, true, false, &rules[i], c, |_| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok(stub(tag))
            })
            .expect("cached lookup");
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        misses.load(Ordering::Relaxed)
    };

    // Cold pass: all 4 entries miss.
    assert_eq!(run_pass(&base_rules), 4);
    // Warm pass: all 4 hit on disk.
    assert_eq!(run_pass(&base_rules), 0);

    // Independent change in each scoped bucket invalidates only that 1 entry; 3 remain warm.
    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        // Immediate replay with the mutated rules is 100% warm again.
        assert_eq!(run_pass(&mutated), 0);
    }

    // Aux-only edit leaves both `build_digest` and `rules` unchanged: 0 misses.
    assert_eq!(run_pass(&base_rules), 0);
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}

#[cfg(test)]
#[test]
fn intel_forms_exact_f16_toggles_build_key_while_zero_stays_unchanged() {
    use larp_shader::emit::{
        INTEL_COMMITTED_GUARD, INTEL_EXACT_F16, INTEL_KEEP_OLD, INTEL_LDS_WAVE_FENCE,
        INTEL_LDS_WAVE_FENCE_COALESCED, INTEL_NATIVE_F16, INTEL_PERM_UBFE, INTEL_RAW_LOAD_FUSE,
        INTEL_RAY_ORDERED, INTEL_SCALAR_LOAD_FUSE, INTEL_TABLE_ATOMICS, INTEL_WAVE64_BALLOT_CACHE,
    };
    let zero_a = build_for(0, false);
    let zero_b = build_for(0, false);
    assert_eq!(zero_a, zero_b);

    let only_f16 = build_for(INTEL_EXACT_F16, false);
    assert_ne!(zero_a, only_f16, "setting bit 32 must change shader_cache build key");

    let only_perm = build_for(INTEL_PERM_UBFE, false);
    assert_ne!(zero_a, only_perm, "setting bit 64 must change shader_cache build key");
    assert_ne!(only_f16, only_perm, "bit 32 and bit 64 must produce distinct shader_cache build keys");

    let only_ballot = build_for(INTEL_WAVE64_BALLOT_CACHE, false);
    assert_ne!(zero_a, only_ballot, "setting bit 128 must change shader_cache build key");
    assert_ne!(only_f16, only_ballot, "bit 32 and bit 128 must produce distinct shader_cache build keys");
    assert_ne!(only_perm, only_ballot, "bit 64 and bit 128 must produce distinct shader_cache build keys");

    let only_keep_old = build_for(INTEL_KEEP_OLD, false);
    assert_ne!(zero_a, only_keep_old, "setting bit 256 must change shader_cache build key");
    assert_ne!(only_ballot, only_keep_old, "bit 128 and bit 256 must produce distinct shader_cache build keys");

    let only_scalar_fuse = build_for(INTEL_SCALAR_LOAD_FUSE, false);
    assert_ne!(zero_a, only_scalar_fuse, "setting bit 512 must change shader_cache build key");
    assert_ne!(
        only_keep_old, only_scalar_fuse,
        "bit 256 and bit 512 must produce distinct shader_cache build keys"
    );

    let only_raw_fuse = build_for(INTEL_RAW_LOAD_FUSE, false);
    assert_ne!(zero_a, only_raw_fuse, "setting bit 1024 must change shader_cache build key");
    assert_ne!(
        only_scalar_fuse, only_raw_fuse,
        "bit 512 and bit 1024 must produce distinct shader_cache build keys"
    );

    let only_native_f16 = build_for(INTEL_NATIVE_F16, false);
    let exact_and_native_f16 = build_for(INTEL_EXACT_F16 | INTEL_NATIVE_F16, false);
    assert_ne!(zero_a, only_native_f16, "setting bit 2048 must change shader_cache build key");
    assert_ne!(
        only_f16, only_native_f16,
        "bit 32 and bit 2048 must produce distinct shader_cache build keys"
    );
    assert_ne!(
        only_raw_fuse, only_native_f16,
        "bit 1024 and bit 2048 must produce distinct shader_cache build keys"
    );
    assert_ne!(
        zero_a, exact_and_native_f16,
        "setting bits 32|2048 must change shader_cache build key"
    );
    assert_ne!(
        only_f16, exact_and_native_f16,
        "toggling bit 2048 alongside bit 32 must change shader_cache build key"
    );

    let base = INTEL_COMMITTED_GUARD
        | INTEL_TABLE_ATOMICS
        | INTEL_LDS_WAVE_FENCE
        | INTEL_RAY_ORDERED
        | INTEL_LDS_WAVE_FENCE_COALESCED;
    let base_key = build_for(base, false);
    let base_with_f16 = build_for(base | INTEL_EXACT_F16, false);
    let base_with_f16_and_perm = build_for(base | INTEL_EXACT_F16 | INTEL_PERM_UBFE, false);
    let base_with_ballot = build_for(base | INTEL_EXACT_F16 | INTEL_PERM_UBFE | INTEL_WAVE64_BALLOT_CACHE, false);
    let base_with_keep_old = build_for(
        base | INTEL_EXACT_F16 | INTEL_PERM_UBFE | INTEL_WAVE64_BALLOT_CACHE | INTEL_KEEP_OLD,
        false,
    );
    let base_with_scalar = build_for(
        base | INTEL_EXACT_F16
            | INTEL_PERM_UBFE
            | INTEL_WAVE64_BALLOT_CACHE
            | INTEL_KEEP_OLD
            | INTEL_SCALAR_LOAD_FUSE,
        false,
    );
    let base_with_all = build_for(
        base | INTEL_EXACT_F16
            | INTEL_PERM_UBFE
            | INTEL_WAVE64_BALLOT_CACHE
            | INTEL_KEEP_OLD
            | INTEL_SCALAR_LOAD_FUSE
            | INTEL_RAW_LOAD_FUSE,
        false,
    );
    let base_with_native_f16 = build_for(
        base | INTEL_EXACT_F16
            | INTEL_PERM_UBFE
            | INTEL_WAVE64_BALLOT_CACHE
            | INTEL_KEEP_OLD
            | INTEL_SCALAR_LOAD_FUSE
            | INTEL_RAW_LOAD_FUSE
            | INTEL_NATIVE_F16,
        false,
    );
    assert_ne!(zero_a, base_key);
    assert_ne!(base_key, base_with_f16, "toggling bit 32 on Intel forms must change shader_cache build key");
    assert_ne!(
        base_with_f16, base_with_f16_and_perm,
        "toggling bit 64 on Intel forms must change shader_cache build key"
    );
    assert_ne!(
        base_with_f16_and_perm, base_with_ballot,
        "toggling bit 128 on Intel forms must change shader_cache build key"
    );
    assert_ne!(
        base_with_ballot, base_with_keep_old,
        "toggling bit 256 on Intel forms must change shader_cache build key"
    );
    assert_ne!(
        base_with_keep_old, base_with_scalar,
        "toggling bit 512 on Intel forms must change shader_cache build key"
    );
    assert_ne!(
        base_with_scalar, base_with_all,
        "toggling bit 1024 on Intel forms must change shader_cache build key"
    );
    assert_ne!(
        base_with_all, base_with_native_f16,
        "toggling bit 2048 on Intel forms must change shader_cache build key"
    );
}

#[cfg(test)]
#[test]
fn host_amd_windows_toggles_build_key_while_false_stays_unchanged() {
    use larp_shader::emit::INTEL_EXACT_F16;
    let non_amd_win_a = build_for(0, false);
    let non_amd_win_b = build_for(0, false);
    assert_eq!(non_amd_win_a, non_amd_win_b);

    let amd_win = build_for(0, true);
    assert_ne!(
        non_amd_win_a, amd_win,
        "host_amd_windows=true must change shader_cache build key"
    );

    let intel_key = build_for(INTEL_EXACT_F16, false);
    assert_ne!(amd_win, intel_key, "Windows AMD key must stay distinct from Intel forms key");
    assert_ne!(
        intel_key,
        build_for(INTEL_EXACT_F16, true),
        "toggling host_amd_windows must change shader_cache build key"
    );
}
