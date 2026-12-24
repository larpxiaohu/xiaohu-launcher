// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released; LICENSE.txt, NOTICES.txt), as C functions for `xiaohu_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of three pools of the allocator's: by what the heap
// may hold (textures that are targets, and those that are not: as the lowest heap tier wants them),
// and the textures placed on 4 KiB apart from the others (below).
// The pools have a fixed heap size. That is what keeps the allocator's own budget rule out: in its
// default pools, and in a pool that sizes its heaps itself, an allocation made while the process is
// over the system's budget gets a heap of its own before the heaps there are looked at
// (`CalcAllocationParams`, `AllocateMemory`), so their free space is never taken again and every
// texture is a heap. A pool with a fixed heap size has no such path. Whether a pool may make a heap
// is the caller's word (`grow`).
//
// A small texture is placed on 4 KiB where the host allows it (`on_4k`): at the default alignment
// every texture takes a multiple of 64 KiB, and most streamed textures are smaller than that. The
// allocator asks for it only on its own `CreateResource` path, which would own the texture; here
// the caller's `AllocateMemory` is given the sizes the device answers. These textures have heaps of
// their own: tens of thousands of pieces of a few KiB, taken and given back among pieces of
// megabytes, leave free space in which no large texture fits, and a heap is then made for one with
// hundreds of megabytes free (a drive as a Series S: 12 heaps made so with 600 to 870 MB free).
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"

#include <atomic>
#include <unordered_map>

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };
// {6D3F9F2C-A405-4C1D-B7E2-4F801C3BAD55}
static const GUID TRACKED_PIECE_IID = { 0x6d3f9f2c, 0xa405, 0x4c1d, { 0xb7, 0xe2, 0x4f, 0x80, 0x1c, 0x3b, 0xad, 0x55 } };

// The priority of a heap of streamed textures. Set while `trackedLock` is held, so that the heap's mark
// and its priority change together whichever threads place, release and review.
static void set_priority(ID3D12Heap* heap, D3D12_RESIDENCY_PRIORITY priority) {
    ID3D12Device1* device1 = nullptr;
    if (SUCCEEDED(heap->GetDevice(IID_PPV_ARGS(&device1)))) {
        ID3D12Pageable* pageable = heap;
        device1->SetResidencyPriority(1, &pageable, &priority);
        device1->Release();
    }
}

struct TrackedHeap {
    UINT64 liveCount;
    UINT64 lastUseMs;
    bool demoted;
};

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0] textures that are no targets, [1] targets, [2] textures placed on 4 KiB (no targets).
    D3D12MA::Pool* pools[3];
    UINT64 block;
    // Pieces are placed in the smallest free space that takes them (`xiaohu_d3d12ma_set_fit`).
    bool fit;
    BOOL prioritizeTargets;
    BOOL trackStreamedHeaps;
    SRWLOCK trackedLock;
    std::unordered_map<ID3D12Heap*, TrackedHeap> tracked;
};

// Lightweight COM wrapper around a D3D12MA::Allocation for non-target pooled
// streamed textures when the VRAM governor is active. Removes the heap entry
// from `heaps->tracked` BEFORE releasing `alloc`, guaranteeing any ID3D12Heap*
// found under `trackedLock` still holds a live COM reference.
class TrackedPiece final : public IUnknown {
    std::atomic<ULONG> refs;
    Heaps* heaps;
    D3D12MA::Allocation* alloc;
    ID3D12Heap* heap;

public:
    TrackedPiece(Heaps* h, D3D12MA::Allocation* a, ID3D12Heap* backing)
        : refs(1), heaps(h), alloc(a), heap(backing) {}

    D3D12MA::Allocation* allocation() const noexcept { return alloc; }

    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void** ppv) override {
        if (!ppv) return E_POINTER;
        if (riid == IID_IUnknown || riid == TRACKED_PIECE_IID) {
            AddRef();
            *ppv = (riid == TRACKED_PIECE_IID) ? static_cast<void*>(this) : static_cast<IUnknown*>(this);
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }

    ULONG STDMETHODCALLTYPE AddRef() override {
        return refs.fetch_add(1, std::memory_order_relaxed) + 1;
    }

    ULONG STDMETHODCALLTYPE Release() override {
        ULONG r = refs.fetch_sub(1, std::memory_order_acq_rel) - 1;
        if (r == 0) {
            AcquireSRWLockExclusive(&heaps->trackedLock);
            auto it = heaps->tracked.find(heap);
            if (it != heaps->tracked.end()) {
                if (it->second.liveCount > 1) {
                    it->second.liveCount -= 1;
                } else {
                    // The allocator keeps empty heaps for the next textures, and this mark goes: a
                    // demoted one would hold those at low priority with nobody left to raise it.
                    if (it->second.demoted) set_priority(heap, D3D12_RESIDENCY_PRIORITY_NORMAL);
                    heaps->tracked.erase(it);
                }
            }
            ReleaseSRWLockExclusive(&heaps->trackedLock);
            alloc->Release();
            delete this;
        }
        return r;
    }
};

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The allocator and its pools of heaps of `block` bytes.
extern "C" HRESULT xiaohu_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, BOOL prioritizeTargets, BOOL trackStreamedHeaps, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps* made = new Heaps();
    made->allocator = nullptr;
    made->pools[0] = nullptr;
    made->pools[1] = nullptr;
    made->pools[2] = nullptr;
    made->block = block;
    made->fit = false;
    made->prioritizeTargets = prioritizeTargets;
    made->trackStreamedHeaps = trackStreamedHeaps;
    InitializeSRWLock(&made->trackedLock);
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made->allocator);
    for (int i = 0; SUCCEEDED(hr) && i < 3; ++i) {
        D3D12MA::POOL_DESC pool = {};
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        pool.BlockSize = block;
        if (prioritizeTargets && i == 1) pool.ResidencyPriority = D3D12_RESIDENCY_PRIORITY_HIGH;
        hr = made->allocator->CreatePool(&pool, &made->pools[i]);
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made->pools)
            if (pool) pool->Release();
        if (made->allocator) made->allocator->Release();
        delete made;
        return hr;
    }
    *heaps = made;
    return S_OK;
}

// Shared with the Rust placed-resource path. Counts rounded mip0 tiles
// before the driver sees a request for small placement.
extern "C" int xiaohu_mip0_fits_small(const D3D12_RESOURCE_DESC* desc);
// Opt-in switch (`XIAOHU_SMALL_ALIGN_ARRAYS=1`): when non-zero, also probe 4 KiB
// placement for arrays and volumes whose total footprint exceeds 128 KiB.
extern "C" int xiaohu_small_align_arrays();

// The most a texture takes at the default alignment when `XIAOHU_SMALL_ALIGN_ARRAYS`
// is off (default). Larger pieces still route to `target` via `pool_for` so they
// never fragment the dedicated 4 KiB pool.
static const UINT64 SMALL_MOST = 128 << 10;

// Alignment eligibility is per mip-zero slice, but fragmentation depends on the
// entire allocation. Keep only genuinely small pieces in the dedicated 4 KiB pool.
constexpr int pool_for(bool on_small, UINT64 bytes, int target) {
    return on_small && bytes <= (128ULL << 10) ? 2 : target;
}
static_assert(pool_for(true, 128 << 10, 0) == 2);
static_assert(pool_for(true, 132 << 10, 0) == 0);
static_assert(pool_for(false, 4096, 1) == 1);

// What `desc` takes placed on 4 KiB, where that is allowed and is less than `whole` (what it takes
// at the default alignment): `desc` then names that alignment, as the placed texture's description
// must. Not for a target (the host allows those only the default) nor a texture of several samples.
// A host that cannot place on 4 KiB answers with the default alignment, with a size made larger so
// that it can align the texture itself (vkd3d-proton, where the driver wants more), or with no
// size: each leaves `desc` as it was.
static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if ((whole->SizeInBytes > SMALL_MOST && !xiaohu_small_align_arrays()) || !xiaohu_mip0_fits_small(desc))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = device->GetResourceAllocationInfo(0, 1, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `xiaohu_d3d12ma_texture`'s, without the 4.
static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how) {
    *texture = nullptr;
    *how = 0;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    if (info->SizeInBytes > heaps->block) {
        D3D12MA::ALLOCATION_DESC own = {};
        own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
        own.ExtraHeapFlags = holds(target);
        own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
        hr = heaps->allocator->AllocateMemory(&own, info, &piece);
        if (SUCCEEDED(hr) && target && heaps->prioritizeTargets) {
            ID3D12Device1* device1 = nullptr;
            if (SUCCEEDED(device->QueryInterface(IID_PPV_ARGS(&device1)))) {
                ID3D12Pageable* heap = piece->GetHeap();
                const D3D12_RESIDENCY_PRIORITY priority = D3D12_RESIDENCY_PRIORITY_HIGH;
                device1->SetResidencyPriority(1, &heap, &priority);
                device1->Release();
            }
        }
        *how = 2;
    } else {
        D3D12MA::ALLOCATION_DESC in = {};
        in.CustomPool = heaps->pools[pool_for(on_small, info->SizeInBytes, target)];
        const D3D12MA::ALLOCATION_FLAGS fit =
            heaps->fit ? D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY : D3D12MA::ALLOCATION_FLAG_NONE;
        in.Flags = grow ? fit : fit | D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE;
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (FAILED(hr) && !grow) {
            in.Flags = fit;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            *how = 1;
        }
    }
    if (FAILED(hr)) return hr;
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) {
        ID3D12Heap* backing = piece->GetHeap();
        if (heaps->trackStreamedHeaps && !target && info->SizeInBytes <= heaps->block && backing != nullptr) {
            const UINT64 nowMs = GetTickCount64();
            AcquireSRWLockExclusive(&heaps->trackedLock);
            TrackedHeap& entry = heaps->tracked[backing];
            entry.liveCount += 1;
            entry.lastUseMs = nowMs;
            ReleaseSRWLockExclusive(&heaps->trackedLock);
            // TrackedPiece owns `piece` and releases it after removing from `tracked`.
            TrackedPiece* wrapped = new TrackedPiece(heaps, piece, backing);
            hr = (*texture)->SetPrivateDataInterface(PIECE, wrapped);
            wrapped->Release();
            if (FAILED(hr) && *texture) {
                (*texture)->Release();
                *texture = nullptr;
            }
            return hr;
        }
        hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    }
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

// A texture of `asked` in `state`, placed in a piece of a heap; `bytes` is the piece's size. With
// `grow` its pool may make a heap for it; without, it is placed in the heaps there are, and only
// where none has room is a heap made all the same (`how` 1: the texture is needed). A texture
// larger than a heap gets a heap of its own (`how` 2). `how` has 4 added for a texture placed on
// 4 KiB, and `saved` is what that took less than the default alignment would have. A texture the
// device said it places on 4 KiB and then does not is placed at the default alignment.
extern "C" HRESULT xiaohu_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    D3D12_RESOURCE_DESC desc = *asked;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = device->GetResourceAllocationInfo(0, 1, &desc);
    if (whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    D3D12_RESOURCE_ALLOCATION_INFO info = whole;
    // Dedicated heaps have no neighbours to use the tail. Do not probe or
    // count small-alignment savings when the default footprint exceeds a block.
    if (whole.SizeInBytes <= heaps->block && on_4k(device, &desc, &info)) {
        *bytes = info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info, true, state, grow, texture, how))) {
            *how += 4;
            *saved = whole.SizeInBytes - info.SizeInBytes;
            return S_OK;
        }
        desc.Alignment = 0;
    }
    *bytes = whole.SizeInBytes;
    return place(heaps, device, &desc, &whole, false, state, grow, texture, how);
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
// Whether `heaps`' pools keep the heaps that empty, for the layer to give back by its ceiling
// (`xiaohu_d3d12ma_keep_empty`); off, the allocator's default, they give them back as upstream does.
extern "C" void xiaohu_d3d12ma_set_keep_empty(Heaps* heaps, int keep) {
    heaps->allocator->XiaohuSetKeepEmptyBlocks(keep != 0);
}

// Whether a piece goes into the smallest free space that takes it, which leaves larger spaces whole.
// Off, the allocator looks among larger spaces first, which is a shorter search. Set before the
// first piece.
extern "C" void xiaohu_d3d12ma_set_fit(Heaps* heaps, int fit) {
    heaps->fit = fit != 0;
}

extern "C" void xiaohu_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then), and how
// many of them are empty and kept. What `xiaohu_d3d12ma_bytes` counts beyond these bytes is in heaps
// of one texture.
extern "C" void xiaohu_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes, UINT64* spare) {
    *count = 0;
    *bytes = 0;
    *spare = 0;
    for (D3D12MA::Pool* pool : heaps->pools) {
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
        *spare += pool->GetEmptyBlockCount();
    }
}

// The bytes of the pools' empty heaps together: how many there are, which the pools keep as heaps
// empty and fill (no pass over the heaps), by the heaps' one size.
extern "C" UINT64 xiaohu_d3d12ma_empty_bytes(Heaps* heaps) {
    UINT64 empty = 0;
    for (D3D12MA::Pool* pool : heaps->pools) empty += pool->GetEmptyBlockCount();
    return empty * heaps->block;
}

// The pool holding the heap that has been empty the longest, and when it emptied (`GetTickCount64`,
// ms); null with no empty heap. A pass over the heaps.
static D3D12MA::Pool* oldest_empty(Heaps* heaps, UINT64* since) {
    D3D12MA::Pool* oldest = nullptr;
    *since = UINT64_MAX;
    for (D3D12MA::Pool* pool : heaps->pools) {
        UINT64 at = 0;
        if (pool->GetOldestEmptySince(&at) && at < *since) {
            oldest = pool;
            *since = at;
        }
    }
    return oldest;
}

// How long, in ms, the heap that has been empty the longest has been empty, whichever pool holds
// it; 0 with none. A pass over the heaps: for a line, not a frame.
extern "C" UINT64 xiaohu_d3d12ma_oldest_empty_ms(Heaps* heaps) {
    UINT64 since = 0;
    return oldest_empty(heaps, &since) ? GetTickCount64() - since : 0;
}

// Gives empty heaps back to the driver until the pools together hold `max_bytes` of them or fewer,
// the heap that has been empty the longest first, whichever pool holds it (the ceiling is
// `crate::cardmem`'s word, by the card's room). `min_age_ms` leaves blocks emptied more recently
// than that duration untouched (`0` means no minimum age). Pools keep all empty blocks only when
// `xiaohu_d3d12ma_set_keep_empty` is enabled (Intel); upstream mode outside Intel keeps at most one
// spare per pool. Cheap while the pools hold no more than `max_bytes`.
extern "C" void xiaohu_d3d12ma_keep_empty(Heaps* heaps, UINT64 max_bytes, UINT64 min_age_ms) {
    UINT64 empty = xiaohu_d3d12ma_empty_bytes(heaps);
    while (empty > max_bytes) {
        UINT64 since = 0;
        D3D12MA::Pool* oldest = oldest_empty(heaps, &since);
        if (oldest == nullptr) break;
        if (min_age_ms != 0 && GetTickCount64() - since < min_age_ms) break;
        if (!oldest->ReleaseOldestEmptyBlock(min_age_ms)) break;
        empty -= heaps->block;
    }
}

// Ensures `heaps->pools[pool_index]` holds at least one full empty block of `heaps->block` bytes
// ready for future allocations: if a full empty block already exists, returns S_OK with `*grew = 0`.
// Otherwise allocates one block-sized piece (triggering CreateBlock) and immediately releases it so
// D3D12MA retains the new empty block as its single empty-block spare (`m_HasEmptyBlock`).
extern "C" HRESULT xiaohu_d3d12ma_pregrow(Heaps* heaps, int pool_index, int* grew) {
    *grew = 0;
    if (!heaps || pool_index < 0 || pool_index >= 3) return E_INVALIDARG;
    D3D12MA::Pool* pool = heaps->pools[pool_index];
    D3D12MA::DetailedStatistics ds = {};
    pool->CalculateStatistics(&ds);
    if (ds.UnusedRangeSizeMax >= heaps->block) {
        return S_OK;
    }
    D3D12MA::ALLOCATION_DESC in = {};
    in.CustomPool = pool;
    in.Flags = D3D12MA::ALLOCATION_FLAG_NONE;
    D3D12_RESOURCE_ALLOCATION_INFO info = {};
    info.SizeInBytes = heaps->block;
    info.Alignment = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr = heaps->allocator->AllocateMemory(&in, &info, &piece);
    if (SUCCEEDED(hr) && piece) {
        piece->Release();
        *grew = 1;
    }
    return hr;
}

// The heaps of streamed textures that are no targets, `rows` of three words each: the heap (a name
// to compare, not a reference), the textures alive in it, and whether it is demoted. Returns how many
// there are; no more than `cap` are written.
extern "C" UINT32 xiaohu_d3d12ma_tracked(Heaps* heaps, UINT64* rows, UINT32 cap) {
    if (!heaps || !heaps->trackStreamedHeaps || (!rows && cap != 0)) return 0;
    UINT32 count = 0;
    AcquireSRWLockShared(&heaps->trackedLock);
    for (const auto& kv : heaps->tracked) {
        if (count < cap) {
            rows[3 * count] = reinterpret_cast<UINT64>(kv.first);
            rows[3 * count + 1] = kv.second.liveCount;
            rows[3 * count + 2] = kv.second.demoted ? 1 : 0;
        }
        ++count;
    }
    ReleaseSRWLockShared(&heaps->trackedLock);
    return count;
}

// Demotes the heap named `heap` to low priority, if it still has at most `mostLive` textures (the
// caller found that many unused) and none was placed in it for `coldMs`. With `raise`, brings a demoted
// one back to normal, whatever it holds. Whether it did.
extern "C" BOOL xiaohu_d3d12ma_mark(Heaps* heaps, UINT64 heap, UINT64 mostLive, UINT64 coldMs, BOOL raise) {
    if (!heaps || !heaps->trackStreamedHeaps) return FALSE;
    const UINT64 nowMs = GetTickCount64();
    BOOL done = FALSE;
    AcquireSRWLockExclusive(&heaps->trackedLock);
    auto it = heaps->tracked.find(reinterpret_cast<ID3D12Heap*>(heap));
    if (it != heaps->tracked.end()) {
        TrackedHeap& info = it->second;
        const bool cold = info.liveCount <= mostLive && nowMs >= info.lastUseMs && nowMs - info.lastUseMs >= coldMs;
        if (raise ? info.demoted : (!info.demoted && cold)) {
            info.demoted = !raise;
            // A heap found here has a texture alive in it, which holds it.
            set_priority(it->first, raise ? D3D12_RESIDENCY_PRIORITY_NORMAL : D3D12_RESIDENCY_PRIORITY_LOW);
            done = TRUE;
        }
    }
    ReleaseSRWLockExclusive(&heaps->trackedLock);
    return done;
}

// Collects up to `cap` AddRef'd previously-demoted non-target streamed-texture
// heaps and clears their demoted flag. Caller must Release each returned ID3D12Heap*.
extern "C" UINT32 xiaohu_d3d12ma_restore_demoted_heaps(Heaps* heaps, ID3D12Heap** out, UINT32 cap) {
    if (!heaps || !heaps->trackStreamedHeaps || !out || cap == 0) return 0;
    UINT32 count = 0;
    AcquireSRWLockExclusive(&heaps->trackedLock);
    for (auto& kv : heaps->tracked) {
        if (count >= cap) break;
        TrackedHeap& info = kv.second;
        if (info.liveCount > 0 && info.demoted) {
            info.demoted = false;
            kv.first->AddRef();
            out[count++] = kv.first;
        }
    }
    ReleaseSRWLockExclusive(&heaps->trackedLock);
    return count;
}

// GetPrivateData gives the caller one reference. Query before publishing the
// resource, so maintenance never queries a driver under the handles' lock.
// Unwraps TrackedPiece when streamed-heap tracking is enabled.
extern "C" D3D12MA::Allocation* xiaohu_d3d12ma_location(ID3D12Resource* texture, UINT64* heap, UINT64* bytes) noexcept {
    IUnknown* unk = nullptr;
    UINT size = sizeof(unk);
    if (FAILED(texture->GetPrivateData(PIECE, &size, &unk)) || !unk) return nullptr;
    D3D12MA::Allocation* piece = nullptr;
    TrackedPiece* wrapped = nullptr;
    if (SUCCEEDED(unk->QueryInterface(TRACKED_PIECE_IID, reinterpret_cast<void**>(&wrapped))) && wrapped) {
        piece = wrapped->allocation();
        if (piece) piece->AddRef();
        wrapped->Release();
        unk->Release();
        if (!piece) return nullptr;
    } else {
        piece = static_cast<D3D12MA::Allocation*>(unk);
    }
    *heap = reinterpret_cast<UINT64>(piece->GetHeap());
    *bytes = piece->GetSize();
    return piece;
}

extern "C" BOOL xiaohu_d3d12ma_leaving(D3D12MA::Allocation* piece) noexcept {
    return piece && piece->XiaohuLeaving();
}

// State per pool: revision, bytes pending return, heaps draining, heap count,
// occupied bytes. Each pool reports pending and occupied under the same lock.
extern "C" void xiaohu_d3d12ma_state(Heaps* heaps, UINT64* state) noexcept {
    for (int i = 0; i < 3; ++i) {
        UINT64* s = state + 5 * i;
        heaps->pools[i]->XiaohuState(s, s + 1, s + 2, s + 3, s + 4);
    }
}

// Each row belongs to the requested pool. The caller caches it with the
// revision and occupancy threshold and retries a raced scan on the next look.
extern "C" BOOL xiaohu_d3d12ma_sparse(Heaps* heaps, UINT32 pool, UINT64 revision, UINT64 most,
                                   UINT64* pairs, UINT64 capacity, UINT64* count) noexcept {
    return (pool == 0 || pool == 2) && most <= 1000 &&
        heaps->pools[pool]->XiaohuSparse(revision, most, pairs, capacity, count);
}

extern "C" BOOL xiaohu_d3d12ma_drain(Heaps* heaps, UINT32 pool, UINT64 heap, UINT64 taken) noexcept {
    return (pool == 0 || pool == 2) && heaps->pools[pool]->XiaohuDrain(heap, taken);
}
