//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in two pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::texevents`).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn larp_d3d12ma_create(
        device: *mut c_void,
        adapter: *mut c_void,
        block: u64,
        flags: u32,
        heaps: *mut *mut c_void,
    ) -> HRESULT;
    fn larp_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn larp_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn larp_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
    // LarpCity PR #5691: heap compaction.
    fn larp_d3d12ma_where(heaps: *mut c_void, texture: *mut c_void, heap: *mut u64, taken: *mut u64, size: *mut u64);
    fn larp_d3d12ma_sparse(heaps: *mut c_void, most: u64, sparse: *mut u64, cap: u64, count: *mut u64, free: *mut u64);
    fn larp_d3d12ma_relocate(
        heaps: *mut c_void,
        device: *mut c_void,
        old: *mut c_void,
        state: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
    ) -> HRESULT;
}

/// The size of a heap of the pools': textures of up to this are cut from
/// such heaps (the allocator's own default size for its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;

const INFO_CACHE: u32 = 1;
const NARROW_SEARCH: u32 = 2;

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    let flags = INFO_CACHE | NARROW_SEARCH;
                    larp_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), BLOCK, flags, &mut allocator).ok()?;
                    Ok(Allocator(allocator))
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        BLOCK >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = crate::cardmem::may_grow(BLOCK);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        larp_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once)"
            );
        });
        return None;
    }
    match how & 3 {
        1 => crate::cardmem::add(crate::cardmem::PAST_TARGET, 1),
        2 => crate::cardmem::add(crate::cardmem::OWN_HEAP, 1),
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { larp_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The heap `texture` was placed in, as a number (never 0); `None` for a
/// texture with a heap of its own, or one not placed here.
/// (LarpCity PR #5691: heap compaction.)
pub(crate) fn heap_of(texture: &ID3D12Resource) -> Option<u64> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heap, mut taken, mut size) = (0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run, the texture is the caller's
    // live reference; the out pointers are ours.
    unsafe { larp_d3d12ma_where(allocator.0, texture.as_raw(), &mut heap, &mut taken, &mut size) };
    (heap != 0).then_some(heap)
}

/// The heaps of the non-target pools that hold at most `most_milli`
/// thousandths of their size and whose own pool has denser heaps with free
/// space, those that hold least first (at most `cap`), and the sum of denser
/// free bytes across pools that have at least one eligible sparse heap.
/// (LarpCity PR #5691: heap compaction.)
pub(crate) fn sparse(most_milli: u64, cap: usize) -> Option<(Vec<u64>, u64)> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut heaps = vec![0u64; cap];
    let (mut count, mut free) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; `heaps` has room for `cap`
    // numbers; the out pointers are ours.
    unsafe { larp_d3d12ma_sparse(allocator.0, most_milli, heaps.as_mut_ptr(), cap as u64, &mut count, &mut free) };
    heaps.truncate(count as usize);
    Some((heaps, free))
}

/// A texture like `old` (its description, in the copy-destination state),
/// placed in the free space of a heap of the same pool that holds at least as
/// much as `old`'s heap: no heap is made for it. `None` where there is no such
/// room, or `old` was not placed in a non-target pool's heap. `old` is left as
/// it is: the caller copies it into the new texture and lets it go, and its
/// heap empties with the last.
/// (LarpCity PR #5691: heap compaction.)
pub(crate) fn relocate(host: &crate::host::Host, old: &ID3D12Resource) -> Option<(ID3D12Resource, u64)> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_COPY_DEST;
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let mut texture = std::ptr::null_mut();
    let mut bytes = 0u64;
    // SAFETY: the allocator, the device and `old` are live; the out pointers
    // are ours.
    let made = unsafe {
        larp_d3d12ma_relocate(
            allocator.0,
            host.device.as_raw(),
            old.as_raw(),
            D3D12_RESOURCE_STATE_COPY_DEST.0,
            &mut texture,
            &mut bytes,
        )
    };
    if made.is_err() || texture.is_null() {
        return None;
    }
    crate::made::at("texture moved to a fuller heap", bytes);
    // SAFETY: a reference the call gave us.
    Some((unsafe { ID3D12Resource::from_raw(texture) }, bytes))
}

/// Whether the pools' heaps hold enough free space for their textures to be
/// moved together ([`sparse`], `crate::mips` `compact`): `heaps` bytes of
/// heaps, `taken` of them in pieces. Past [`COMPACT_SLACK_BLOCKS`] heaps'
/// worth and a quarter of the heaps, the free space is stranded in heaps
/// that hold a few textures each. With the card past its target
/// (`card_over`), the quarter is not waited for.
/// (LarpCity PR #5691: heap compaction.)
pub(crate) fn compaction_wanted(heaps: u64, taken: u64, block: u64, card_over: bool) -> bool {
    let free = heaps.saturating_sub(taken);
    block != 0 && free >= block.saturating_mul(COMPACT_SLACK_BLOCKS) && (card_over || free.saturating_mul(4) >= heaps)
}

/// [`compaction_wanted`]'s free space, in heaps. (LarpCity PR #5691.)
const COMPACT_SLACK_BLOCKS: u64 = 3;

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    block_usage().map(|[count, pooled, all, _]| [count, pooled, all])
}

/// Same pass, including allocated bytes for compaction.
pub(crate) fn block_usage() -> Option<[u64; 4]> {
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        larp_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        larp_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all, taken])
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::sync::Mutex;

    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_NONE, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC7_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::core::Interface;

    use super::{
        BLOCK, INFO_CACHE, NARROW_SEARCH, larp_d3d12ma_bytes, larp_d3d12ma_create, larp_d3d12ma_sparse,
        larp_d3d12ma_texture, larp_d3d12ma_where,
    };

    /// Serializes tests that exercise the process-global `fail_growths` hook or `growth()`.
    static SHIM_GROWTH_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[repr(C)]
    struct TestHeap {
        heap: u64,
        taken: u64,
        size: u64,
        pool: i32,
    }

    unsafe extern "C" {
        fn larp_d3d12ma_info_key_equal(a: *const D3D12_RESOURCE_DESC, b: *const D3D12_RESOURCE_DESC) -> i32;
        fn larp_d3d12ma_pool_for(target: i32, on_small: i32, size: u64) -> i32;
        fn larp_d3d12ma_block_for_pool(block: u64, pool: i32) -> u64;
        fn larp_d3d12ma_fail_growths(count: i32);
        fn larp_d3d12ma_sparse_test(
            entries: *const TestHeap,
            n: u64,
            most: u64,
            sparse: *mut u64,
            cap: u64,
            count: *mut u64,
            free: *mut u64,
        );
    }

    #[test]
    fn pool_for_routes_all_five_tiers() {
        const MIB: u64 = 1 << 20;
        // SAFETY: pure C helper taking scalar values.
        unsafe {
            // Render/depth targets always route to pool 1.
            assert_eq!(larp_d3d12ma_pool_for(1, 0, 4 << 10), 1);
            assert_eq!(larp_d3d12ma_pool_for(1, 1, 64 << 10), 1);
            assert_eq!(larp_d3d12ma_pool_for(1, 0, 21 * MIB), 1);

            // 4 KiB-aligned non-RT small textures route to pool 2.
            assert_eq!(larp_d3d12ma_pool_for(0, 1, 4 << 10), 2);
            assert_eq!(larp_d3d12ma_pool_for(0, 1, 64 << 10), 2);
            assert_eq!(larp_d3d12ma_pool_for(0, 1, 128 << 10), 2);

            // Medium non-RT (<= 1 MiB) routes to pool 0.
            assert_eq!(larp_d3d12ma_pool_for(0, 0, 64 << 10), 0);
            assert_eq!(larp_d3d12ma_pool_for(0, 0, MIB), 0);

            // Large non-RT (1..4 MiB) routes to pool 3.
            assert_eq!(larp_d3d12ma_pool_for(0, 0, MIB + 1), 3);
            assert_eq!(larp_d3d12ma_pool_for(0, 0, 2 * MIB), 3);
            assert_eq!(larp_d3d12ma_pool_for(0, 0, 4 * MIB), 3);

            // Xlarge non-RT (> 4 MiB, including ~21 MiB 4K BC7 mip chains) routes to pool 4.
            assert_eq!(larp_d3d12ma_pool_for(0, 0, 4 * MIB + 1), 4);
            assert_eq!(larp_d3d12ma_pool_for(0, 0, 21 * MIB), 4);
            assert_eq!(larp_d3d12ma_pool_for(0, 0, BLOCK), 4);
        }
    }

    #[test]
    fn block_for_pool_matches_64mib_sizes() {
        const MIB: u64 = 1 << 20;
        let expected = [32 * MIB, 64 * MIB, 16 * MIB, 32 * MIB, 64 * MIB];
        // SAFETY: pure C helper taking scalar values.
        let actual: [u64; 5] =
            std::array::from_fn(|pool| unsafe { larp_d3d12ma_block_for_pool(BLOCK, pool as i32) });
        assert_eq!(actual, expected);
    }

    #[test]
    fn info_key_equal_checks_every_desc_field() {
        let base = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: 1024,
            Height: 512,
            DepthOrArraySize: 1,
            MipLevels: 10,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let same = base;
        // SAFETY: both pointers reference initialized D3D12_RESOURCE_DESC values.
        assert_eq!(unsafe { larp_d3d12ma_info_key_equal(&base, &same) }, 1);

        let variants: [(&str, D3D12_RESOURCE_DESC); 11] = [
            ("Dimension", D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..base }),
            ("Alignment", D3D12_RESOURCE_DESC { Alignment: 4096, ..base }),
            ("Width", D3D12_RESOURCE_DESC { Width: 2048, ..base }),
            ("Height", D3D12_RESOURCE_DESC { Height: 1024, ..base }),
            ("DepthOrArraySize", D3D12_RESOURCE_DESC { DepthOrArraySize: 6, ..base }),
            ("MipLevels", D3D12_RESOURCE_DESC { MipLevels: 1, ..base }),
            ("Format", D3D12_RESOURCE_DESC { Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..base }),
            (
                "SampleDesc.Count",
                D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..base },
            ),
            (
                "SampleDesc.Quality",
                D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 1 }, ..base },
            ),
            ("Layout", D3D12_RESOURCE_DESC { Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..base }),
            ("Flags", D3D12_RESOURCE_DESC { Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, ..base }),
        ];

        for (field, other) in variants {
            // SAFETY: both pointers reference initialized D3D12_RESOURCE_DESC values.
            assert_eq!(
                unsafe { larp_d3d12ma_info_key_equal(&base, &other) },
                0,
                "expected InfoKey mismatch when {field} differs"
            );
        }
    }

    // LarpCity PR #5691: heap compaction.
    #[test]
    fn compaction_waits_for_stranded_space() {
        const B: u64 = BLOCK;
        // Full heaps, or one heap's worth free: nothing to gain.
        assert!(!super::compaction_wanted(20 * B, 20 * B, B, false));
        assert!(!super::compaction_wanted(20 * B, 19 * B, B, false));
        // 37 heaps holding 16 heaps' worth: >3 blocks free and >25% free.
        assert!(super::compaction_wanted(37 * B, 16 * B, B, false));
        // Three heaps free of forty: under a quarter.
        assert!(!super::compaction_wanted(40 * B, 37 * B, B, false));
        // Exactly a quarter and >= 3 blocks free: 12 heaps with 3 free.
        assert!(super::compaction_wanted(12 * B, 9 * B, B, false));
        // No heaps, or an allocator not made.
        assert!(!super::compaction_wanted(0, 0, B, false));
        assert!(!super::compaction_wanted(10 * B, 0, 0, false));
    }

    // LarpCity PR #5691: heap compaction.
    #[test]
    fn past_the_cards_target_the_slack_alone_decides() {
        const B: u64 = BLOCK;
        // 31 heaps with 4 heaps' worth free: under a quarter, taken only when the card is over.
        let (heaps, taken) = (31 * B, 27 * B);
        assert!(!super::compaction_wanted(heaps, taken, B, false));
        assert!(super::compaction_wanted(heaps, taken, B, true));
        // Two heaps' worth free is below COMPACT_SLACK_BLOCKS even over target.
        assert!(!super::compaction_wanted(40 * B, 38 * B, B, true));
        assert!(!super::compaction_wanted(10 * B, 0, 0, true));
    }

    #[test]
    fn sparse_tracks_elsewhere_per_pool_and_skips_cross_pool_and_rt() {
        const MIB: u64 = 1 << 20;
        let _guard = SHIM_GROWTH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let run = |entries: &[TestHeap], most: u64, cap: usize| -> (Vec<u64>, u64) {
            let mut out = vec![0u64; cap];
            let (mut count, mut free) = (0u64, 0u64);
            // SAFETY: `entries` and `out` are valid slices for the duration of the FFI call.
            unsafe {
                larp_d3d12ma_fail_growths(0);
                larp_d3d12ma_sparse_test(
                    entries.as_ptr(),
                    entries.len() as u64,
                    most,
                    out.as_mut_ptr(),
                    cap as u64,
                    &mut count,
                    &mut free,
                );
            }
            out.truncate(count as usize);
            (out, free)
        };

        // Cross-pool bug regression: a sparse heap in pool 4 MUST NOT be reported when only
        // pool 0 has denser free space (`relocate` cannot cross pools).
        let cross_pool = [
            TestHeap { heap: 0x4001, taken: 8 * MIB, size: 64 * MIB, pool: 4 },
            TestHeap { heap: 0x0001, taken: 20 * MIB, size: 32 * MIB, pool: 0 },
        ];
        assert_eq!(run(&cross_pool, 500, 8), (vec![], 0));

        // Only pools with an eligible sparse heap contribute to `*free`.
        let mixed = [
            TestHeap { heap: 0x4001, taken: 8 * MIB, size: 64 * MIB, pool: 4 },
            TestHeap { heap: 0x4002, taken: 40 * MIB, size: 64 * MIB, pool: 4 }, // 24 MiB free
            TestHeap { heap: 0x0001, taken: 20 * MIB, size: 32 * MIB, pool: 0 }, // 12 MiB free, no sparse heap in pool 0
        ];
        assert_eq!(run(&mixed, 500, 8), (vec![0x4001], 24 * MIB));

        // RT/DS target heaps (pool 1) are never reported and never contribute to `*free`.
        let rt_only = [
            TestHeap { heap: 0x1001, taken: 4 * MIB, size: 64 * MIB, pool: 1 },
            TestHeap { heap: 0x1002, taken: 40 * MIB, size: 64 * MIB, pool: 1 },
        ];
        assert_eq!(run(&rt_only, 500, 8), (vec![], 0));

        // A 100%-full denser heap leaves zero free space in its pool, so sparse heaps in that
        // pool cannot relocate and are not reported.
        let full_denser = [
            TestHeap { heap: 0x0001, taken: 4 * MIB, size: 32 * MIB, pool: 0 },
            TestHeap { heap: 0x0002, taken: 32 * MIB, size: 32 * MIB, pool: 0 },
        ];
        assert_eq!(run(&full_denser, 500, 8), (vec![], 0));

        // Multiple eligible pools: least-taken heaps returned first, `cap` honoured, `*free`
        // sums `elsewhere[p]` over every pool with at least one eligible sparse heap.
        let multi = [
            TestHeap { heap: 0x3001, taken: 10 * MIB, size: 32 * MIB, pool: 3 },
            TestHeap { heap: 0x3002, taken: 20 * MIB, size: 32 * MIB, pool: 3 }, // 12 MiB free
            TestHeap { heap: 0x0001, taken: 2 * MIB, size: 32 * MIB, pool: 0 },
            TestHeap { heap: 0x0002, taken: 24 * MIB, size: 32 * MIB, pool: 0 }, // 8 MiB free
            TestHeap { heap: 0x2001, taken: 1 * MIB, size: 16 * MIB, pool: 2 }, // no denser heap in pool 2 -> dropped
        ];
        assert_eq!(run(&multi, 500, 8), (vec![0x0001, 0x3001], 20 * MIB));
        assert_eq!(run(&multi, 500, 1), (vec![0x0001], 20 * MIB));
    }

    /// The shim's counts of its heaps grow a map and a list, which throw where
    /// memory is short: the shim answers a failure and gives the allocator's
    /// piece back, and nothing is thrown across to Rust (which would end the
    /// process). Also verifies per-pool `sparse` on live WARP D3D12MA heaps.
    #[test]
    fn a_failed_growth_of_the_shims_counts_is_an_answer_and_gives_the_piece_back() {
        use windows::Win32::Foundation::E_OUTOFMEMORY;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

        let _guard = SHIM_GROWTH_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain DXGI and D3D12 calls; the shim's on a device and
        // allocator made here, with pointers to live locals.
        unsafe {
            let Ok(adapter) = CreateDXGIFactory1::<IDXGIFactory4>().and_then(|f| f.EnumWarpAdapter::<IDXGIAdapter>()) else {
                eprintln!("no WARP adapter: skipped");
                return;
            };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                eprintln!("no WARP device: skipped");
                return;
            }
            let device = device.expect("device");
            let mut heaps = std::ptr::null_mut();
            // 16 MiB block: pool 0 uses 8 MiB blocks, pool 4 uses 16 MiB blocks.
            larp_d3d12ma_create(device.as_raw(), adapter.as_raw(), 16 << 20, INFO_CACHE | NARROW_SEARCH, &mut heaps)
                .ok()
                .expect("allocator");
            let small_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 64,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let place = |desc: &D3D12_RESOURCE_DESC, texture: &mut *mut c_void| {
                let (mut bytes, mut how, mut saved) = (0, 0, 0);
                larp_d3d12ma_texture(
                    heaps,
                    device.as_raw(),
                    desc,
                    D3D12_RESOURCE_STATE_COMMON.0,
                    1,
                    texture,
                    &mut bytes,
                    &mut how,
                    &mut saved,
                )
            };
            let taken = || {
                let (mut all, mut taken) = (0, 0);
                larp_d3d12ma_bytes(heaps, &mut all, &mut taken);
                taken
            };

            // Both tries (on 4 KiB, then at the default alignment) fail to count their piece.
            larp_d3d12ma_fail_growths(2);
            let mut raw = std::ptr::null_mut();
            assert_eq!(place(&small_desc, &mut raw), E_OUTOFMEMORY);
            assert!(raw.is_null());
            assert_eq!(taken(), 0, "the allocator's piece is given back");

            // And the shim works on: no lock is left taken, nothing is counted twice.
            larp_d3d12ma_fail_growths(0);
            place(&small_desc, &mut raw).ok().expect("placed once memory is there");
            let texture = ID3D12Resource::from_raw(raw);
            assert!(taken() > 0);
            let (mut heap_id, mut heap_taken, mut heap_size) = (0, 0, 0);
            larp_d3d12ma_where(heaps, texture.as_raw(), &mut heap_id, &mut heap_taken, &mut heap_size);
            assert_ne!(heap_id, 0);
            assert!(heap_taken > 0);
            assert!(heap_size > 0);

            // The sparse heaps' list cannot grow: none is found, nothing is free.
            let (mut sparse, mut count, mut free) = ([0u64; 4], 7, 7);
            larp_d3d12ma_fail_growths(1);
            larp_d3d12ma_sparse(heaps, 1000, sparse.as_mut_ptr(), 4, &mut count, &mut free);
            assert_eq!((count, free), (0, 0));
            drop(texture);
            assert_eq!(taken(), 0);

            // End-to-end per-pool check on WARP: build a denser pool-0 heap (>50% of 8 MiB)
            // alongside a lone sparse pool-4 heap (<=50% of 16 MiB). Pool 4 must NOT be reported.
            let med_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 512,
                Height: 512,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let xl_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 1024,
                Height: 1536,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            let mut held = Vec::new();
            for _ in 0..5 {
                let mut t = std::ptr::null_mut();
                place(&med_desc, &mut t).ok().expect("pool 0 texture");
                held.push(ID3D12Resource::from_raw(t));
            }
            let mut xl = std::ptr::null_mut();
            place(&xl_desc, &mut xl).ok().expect("pool 4 texture");
            held.push(ID3D12Resource::from_raw(xl));

            let (mut sparse, mut count, mut free) = ([0u64; 8], 9, 9);
            larp_d3d12ma_sparse(heaps, 500, sparse.as_mut_ptr(), 8, &mut count, &mut free);
            assert_eq!((count, free), (0, 0), "pool-4 sparse heap must not match pool-0 denser free space");

            drop(held);
            assert_eq!(taken(), 0);
        }
    }
}
