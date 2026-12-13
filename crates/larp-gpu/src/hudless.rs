//! The colour of a presented frame without the title's interface, for
//! frame generation's UI exclusion (DLSS-G's `DLSSG.HUDLess`, FSR's
//! `hudless`): where the interface is drawn into the texture the title
//! presents by one triangle of the interface composite, the texture as it
//! is before that draw is copied into one of our textures in front of it,
//! and the present after the list's submission tags the frame with the
//! copy. Mirrors `victory-gpu`'s `streamline.rs` hudless capture.
//!
//! A copy is recorded by [`before_target_draw`], called from
//! `crate::draw` before a draw into a single colour target with no
//! depth, while frame generation is on ([`wanted`]): the target is one
//! the title presents ([`SHOWN`]) and the draw is the title's interface
//! composite ([`INTERFACE_COMPOSITE`]; `triangle`: one triangle, one
//! instance). One copy a list ([`crate::host::HostList::hudless`]); a
//! list that recorded one has it taken at its submission
//! ([`submitted`], from `crate::host`), and the present of its target
//! ([`presented`], from `crate::dlssfg`) takes the first copy submitted
//! for it since the target's last present.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST,
    ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;

/// The title's interface composite where the interface is no plane of the
/// present: one triangle that blends the interface target over the
/// frame's colour, the frame's last draw into the texture it presents.
/// The hashes are the shaders' content hashes (`pipeline.rs` `Shader::hash`,
/// blake3's first 16 hex digits), as `victory-gpu` names the same draw.
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// Whether draws are looked at for the colour without the interface:
/// frame generation is on (`crate::dlssfg`), and the capture has not been
/// switched off with `LARP_FG_HUDLESS=0` (the escape hatch if the composite
/// detection ever misbehaves on a machine: frame generation then works
/// exactly as it did before this capture existed).
#[inline]
pub(crate) fn wanted() -> bool {
    static OFF: AtomicBool = AtomicBool::new(false);
    static CHECKED: AtomicBool = AtomicBool::new(false);
    if !CHECKED.load(Ordering::Relaxed) {
        let off = std::env::var("LARP_FG_HUDLESS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
        OFF.store(off, Ordering::Relaxed);
        CHECKED.store(true, Ordering::Relaxed);
        if off {
            tracing::info!("hudless: LARP_FG_HUDLESS=0, interface capture off");
        }
    }
    !OFF.load(Ordering::Relaxed) && (crate::dlssfg::generated_each() != 0 || crate::xefg::on())
}

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// Number of hudless capture textures kept in the ring.
const RING_SLOTS: usize = 6;

/// A copy of a presented texture taken in front of the interface composite.
struct Copied<T = ID3D12Resource> {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: T,
    /// GPU lease keeping the ring slot reserved until both the recording host
    /// list and any frame-generation command list reading it have retired.
    lease: Arc<()>,
}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The textures the copies go to in turn (a present reads one while later
/// lists may already be recorded), with their size, format, and per-slot
/// GPU leases.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: [ID3D12Resource; RING_SLOTS],
    leases: [Weak<()>; RING_SLOTS],
}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded,
// presents tagged with one, presents with frame generation on that had
// none, composite draws, those after a copy in their list, draws of other
// pipelines into a presented texture, copies with no free texture.
static HUD_COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;
const HUD_BUSY: usize = 6;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the card's time in the copy [`before_target_draw`] records goes
/// under (`crate::cardzones`): the draw behind it takes a mark of its own.
pub(crate) const CARD_COPY: &str =
    "layer: frame generation's copy of the colour without the interface";

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`:
/// one triangle, one instance), the target as it is now, the frame
/// without the interface, is copied into a texture of ours, recorded into
/// `list` in front of the draw; the present after the list's submission
/// takes it as the colour without the interface. One copy a list. Other
/// pipelines that draw into a presented texture are named in the log once
/// each with their shader hashes: the interface is in the copy if one of
/// them draws it before the composite, and the hashes say whether the
/// composite's are [`INTERFACE_COMPOSITE`]'s.
pub(crate) fn before_target_draw(list: &HostList, target: This, pipeline: &HostPipeline, triangle: bool) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown) {
        return;
    }
    let composite =
        triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Ordering::Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            let hashes: Vec<&str> = pipeline.stages.iter().map(|s| s.shader.hash.as_str()).collect();
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                hashes = ?hashes,
                after_the_copy_in_its_list = list.hudless() != 0,
                "frame generation: this pipeline draws into the texture the title presents (the scene's \
                 composite does; an interface drawn here before the interface composite would be in the \
                 colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Ordering::Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let id = HUD_NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1;
    // The target's host copy and the layout it is in at this point of the
    // list's recording: the copy's barriers bracket from and back to it.
    let Some(host_texture) = crate::resource::host_copy(target) else { return };
    let Some(layout) = list.layout_now(&host_texture) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "frame generation: the presented texture has more than one subresource; no colour without \
                 the interface is copied for it (said once)"
            );
        }
        return;
    };
    let Some((copy, lease)) = hudless_texture(texture, id) else { return };
    crate::cardzones::own(list, CARD_COPY);
    // To a layout that holds the copy's read, the copy, back to the layout
    // the draw's own preparation finds it in.
    let [to, back] = crate::barriers::around(texture, crate::barriers::WHOLE, layout, crate::barriers::ACCESS_COPY_SOURCE);
    list.note_barrier_none(
        &host_texture,
        to.sync[0] == crate::barriers::SYNC_NONE,
        back.sync[1] == crate::barriers::SYNC_NONE,
    );
    list.noted_barrier();
    let l = list.list7();
    crate::barriers::record_textures(l, std::slice::from_ref(&to));
    // SAFETY: an open list; the source is in a copy-source layout in it,
    // ours is a copy's destination; same size, one level, formats of one
    // family.
    unsafe { l.CopyResource(&copy, texture) };
    crate::barriers::record_textures(l, std::slice::from_ref(&back));
    list.keep(&copy);
    // The host copy outlives the title's release of its resource until the
    // list has run, and the lease keeps this ring slot reserved until the
    // title command list retires on the GPU.
    list.hold(Box::new(host_texture));
    list.hold(Box::new(lease.clone()));
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy, lease });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Ordering::Relaxed);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        // SAFETY: a live texture.
        let desc = unsafe { texture.GetDesc() };
        tracing::info!(
            width = desc.Width,
            height = desc.Height,
            format = desc.Format.0,
            pipeline = %pipeline.name,
            state = %pipeline.state,
            "frame generation: the colour without the interface is copied in front of the title's \
             interface composite (first time)"
        );
    }
}

/// Picks the first free slot from `start` around the ring (`strong_count() == 0`),
/// installs a fresh `Weak<()>` in that slot, and returns `(slot_index, Arc<()>)`.
fn acquire_lease_slot(leases: &mut [Weak<()>; RING_SLOTS], start: usize) -> Option<(usize, Arc<()>)> {
    for i in 0..RING_SLOTS {
        let pick = (start + i) % RING_SLOTS;
        if leases[pick].strong_count() == 0 {
            let lease = Arc::new(());
            leases[pick] = Arc::downgrade(&lease);
            return Some((pick, lease));
        }
    }
    None
}

/// One of the six textures the colour without the interface is copied to
/// (the first of them, from `id` on, whose GPU lease has no strong owners),
/// made like `target` in the swap chain's format; `None` if `target` is no
/// plain 2D texture of a format that is shown, or all six slots are leased.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<(ID3D12Resource, Arc<()>)> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                format = desc.Format.0,
                levels = desc.MipLevels,
                samples = desc.SampleDesc.Count,
                "frame generation: the presented texture cannot be copied for the colour without the \
                 interface; none is tagged (said once)"
            );
        }
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut slot = lock(&HUD_TEXTURES);
    if slot.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
        let mut ours = desc;
        ours.Format = format;
        ours.Flags = D3D12_RESOURCE_FLAG_NONE;
        ours.Alignment = 0;
        let textures = (0..RING_SLOTS)
            .map(|_| crate::dlssfg::texture(&ours, D3D12_RESOURCE_STATE_COPY_DEST))
            .collect::<Option<Vec<_>>>()?;
        let textures: [ID3D12Resource; RING_SLOTS] = textures.try_into().ok()?;
        let leases = std::array::from_fn(|_| Weak::new());
        *slot = Some(HudlessTextures { size, format: format.0, textures, leases });
    }
    let ring = slot.as_mut()?;
    if let Some((pick, lease)) = acquire_lease_slot(&mut ring.leases, id as usize) {
        return Some((ring.textures[pick].clone(), lease));
    }
    drop(slot);
    HUD_COUNTS[HUD_BUSY].fetch_add(1, Ordering::Relaxed);
    None
}

fn discard_pending<T>(pending: &mut Vec<Copied<T>>, id: u64) -> bool {
    if id == 0 {
        return false;
    }
    if let Some(i) = pending.iter().position(|c| c.id == id) {
        pending.swap_remove(i);
        true
    } else {
        false
    }
}

/// Drops an unsubmitted copy recorded in a host list that was reset or cleared
/// without submitting, releasing its `HUD_PENDING` slot lease immediately.
pub(crate) fn discard(id: u64) {
    if id == 0 {
        return;
    }
    let mut pending = lock(&HUD_PENDING);
    discard_pending(&mut pending, id);
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn submitted(id: u64) {
    if id == 0 {
        return;
    }
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. Called for every
/// present, frame generation or not: a copy is never left for a later
/// frame's present to take.
pub(crate) fn presented(shown: &ID3D12Resource) -> Option<(ID3D12Resource, Arc<()>)> {
    let shown_addr = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Ordering::Relaxed) == shown_addr) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Ordering::Relaxed) as usize % SHOWN.len()].store(shown_addr, Ordering::Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted.iter().position(|c| c.target == shown_addr).map(|i| submitted.remove(i));
    submitted.retain(|c| c.target != shown_addr);
    if first.is_some() {
        HUD_COUNTS[HUD_TAGGED].fetch_add(1, Ordering::Relaxed);
    } else if wanted() {
        HUD_COUNTS[HUD_MISSING].fetch_add(1, Ordering::Relaxed);
    }
    // Every ten seconds: where the copies stand.
    static REPORT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut report = lock(&REPORT);
    let now = std::time::Instant::now();
    if report.is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(10)) {
        *report = Some(now);
        drop(report);
        let take = |n: usize| HUD_COUNTS[n].swap(0, Ordering::Relaxed);
        tracing::debug!(
            copies = take(HUD_COPIES),
            tagged = take(HUD_TAGGED),
            missing = take(HUD_MISSING),
            composites = take(HUD_COMPOSITES),
            again = take(HUD_AGAIN),
            others = take(HUD_OTHERS),
            busy = take(HUD_BUSY),
            "frame generation: hudless copies, last ten seconds"
        );
    }
    first.map(|c| (c.texture, c.lease))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_slot_lease_blocks_gpu_war_and_reuses_after_all_leases_drop() {
        let mut leases: [Weak<()>; RING_SLOTS] = std::array::from_fn(|_| Weak::new());
        let mut list_holds: Vec<Option<Arc<()>>> = Vec::new();
        let mut fg_retires: Vec<Option<Arc<()>>> = Vec::new();

        // Fill all 6 ring slots; each slot is held by both the recording HostList
        // and the frame-generation command list retirement queue.
        for i in 0..RING_SLOTS {
            let (slot, lease) = acquire_lease_slot(&mut leases, i).expect("free slot");
            assert_eq!(slot, i);
            list_holds.push(Some(lease.clone()));
            fg_retires.push(Some(lease));
        }

        // All 6 slots are leased: a 7th acquisition must fail cleanly.
        assert!(acquire_lease_slot(&mut leases, 0).is_none());

        // Dropping only the recording HostList lease on slot 0 while FG is still
        // reading it must keep slot 0 unavailable (prevents GPU WAR ghosting).
        list_holds[0] = None;
        assert!(acquire_lease_slot(&mut leases, 0).is_none());

        // Dropping only the FG-retire lease on slot 1 while the title list is
        // still in flight must also keep slot 1 unavailable.
        fg_retires[1] = None;
        assert!(acquire_lease_slot(&mut leases, 0).is_none());

        // Once the FG list retires on slot 0, both Arcs are gone and slot 0 is
        // immediately selectable again.
        fg_retires[0] = None;
        let (reused, fresh) = acquire_lease_slot(&mut leases, 3).expect("slot 0 freed");
        assert_eq!(reused, 0);
        assert_eq!(Arc::strong_count(&fresh), 1);
        assert_eq!(leases[0].strong_count(), 1);
        assert!(acquire_lease_slot(&mut leases, 0).is_none());
    }

    #[test]
    fn discard_releases_unsubmitted_pending_lease() {
        let mut leases: [Weak<()>; RING_SLOTS] = std::array::from_fn(|_| Weak::new());
        let mut pending: Vec<Copied<usize>> = Vec::new();
        let mut list_holds: Vec<Option<Arc<()>>> = Vec::new();

        for i in 0..RING_SLOTS {
            let id = (i + 1) as u64;
            let (slot, lease) = acquire_lease_slot(&mut leases, i).expect("free slot");
            assert_eq!(slot, i);
            list_holds.push(Some(lease.clone()));
            pending.push(Copied { id, target: 0x1000, texture: slot, lease });
        }
        assert!(acquire_lease_slot(&mut leases, 0).is_none());

        // `id == 0` (already submitted/taken) is a no-op.
        assert!(!discard_pending(&mut pending, 0));
        assert_eq!(pending.len(), RING_SLOTS);

        // Simulate `HostList::clear()` on unsubmitted list #3: `deferred.clear()`
        // drops the list hold and `hudless::discard(3)` removes the pending copy.
        list_holds[2] = None;
        assert!(acquire_lease_slot(&mut leases, 0).is_none(), "pending copy still holds lease");
        assert!(discard_pending(&mut pending, 3));
        assert!(!discard_pending(&mut pending, 3), "second discard is a no-op");

        let (reused, _fresh) = acquire_lease_slot(&mut leases, 0).expect("discarded slot freed");
        assert_eq!(reused, 2);
        assert_eq!(pending.len(), RING_SLOTS - 1);
    }
}
