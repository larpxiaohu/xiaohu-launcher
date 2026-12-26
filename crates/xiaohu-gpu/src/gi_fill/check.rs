//! The quick passes against the plain ones: the texts, and on a card (`--ignored`) the images, bit for bit, and the time.
//!
//! The plain passes write into the image they read, so what a pixel at a group's edge sees of the next group is left to
//! the card. Here both sets read images of their own and write others: what is compared is what they work out.

use super::*;

use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

/// A plain pass's text, reading the images at u2 and u3 instead of its own.
fn apart(source: &str) -> String {
    let changed = |text: String, from: &str, to: &str| {
        assert_eq!(text.matches(from).count(), 1, "{from}");
        text.replace(from, to)
    };
    let text = changed(
        source.to_owned(),
        "DescriptorTable(SRV(t0))\"",
        "DescriptorTable(SRV(t0)), DescriptorTable(UAV(u2, numDescriptors = 2))\"",
    );
    if source.contains("RWTexture2D<uint> packed") {
        let own = "RWTexture2D<uint> packed : register(u0);";
        let text = changed(text, "packed[uint2(q)]", "packed_in[uint2(q)]");
        changed(text, own, &format!("{own}\nRWTexture2D<uint> packed_in : register(u3);"))
    } else {
        let own = "RWTexture2D<float3> light : register(u0);";
        let text = changed(text, "light[uint2(q)]", "light_in[uint2(q)]");
        changed(text, own, &format!("{own}\nRWTexture2D<float3> light_in : register(u2);"))
    }
}

#[test]
fn the_quick_texts_and_the_plain_ones_apart_compile() {
    let compiles = |source: &str, entry| crate::host::compile(source, entry, s!("cs_5_1")).is_ok();
    for (set, own) in [(Set::Quick, false), (Set::Quick, true), (Set::Skip, false), (Set::Skip, true)] {
        assert!(compiles(&quick_both_source(set, own), s!("fill_both")), "both, {set:?}, apart: {own}");
        for mode in [1, 2] {
            assert!(compiles(&quick_despeckle_source(set, mode, own), s!("despeckle")), "specks {mode}, {set:?}, apart: {own}");
        }
    }
    assert!(compiles(&apart(SMOOTH_SOURCE), s!("smooth")));
    assert!(compiles(&apart(SMOOTH_PACKED_SOURCE), s!("smooth")));
    assert!(compiles(&apart(DESPECKLE_SOURCE), s!("despeckle")));
}

/// The specular light is unpacked and packed by the same lines in both sets.
#[test]
fn the_packing_is_the_plain_sets() {
    let lines = |source: &'static str| {
        let from = source.find("float3 unpack(uint v)").expect("unpack");
        let end = "(m.b << 18);\n}\n";
        let to = source[from..].find(end).expect("the end of pack") + end.len();
        &source[from..from + to]
    };
    assert_eq!(lines(QUICK), lines(SMOOTH_PACKED_SOURCE));
}

/// The numbers the quick shader divides its weights from reach as far as its sums.
#[test]
fn the_quick_constants_hold_every_step() {
    let words = quick_words([1120, 624], 3);
    assert_eq!(words[..4], [1120, 624, 3, 0]);
    assert_eq!(words[4..], [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(words.len(), QUICK_CONSTANTS as usize);
}

/// One pass of a set: its constants, its tables' first views, and its group's sides.
struct Turn {
    pass: Pass,
    words: Vec<u32>,
    tables: Vec<usize>,
    group: u32,
}

// The views: a set's own light and specular light, then what both read.
const PLAIN: usize = 0;
const DEPTH: usize = 2;
const GIVEN: usize = 3;
const QUICKS: usize = 5;
const VIEWS: usize = 7;

/// A row of numbers that is the same at every run (xorshift).
struct Dice(u32);

impl Dice {
    fn roll(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn one_in(&mut self, n: u32) -> bool {
        self.roll() % n == 0
    }

    /// A float of the light's format: five bits of exponent near `level` over `fraction` bits.
    fn float(&mut self, level: u32, unlike: u32, fraction: u32) -> u32 {
        let exponent = level + self.roll() % unlike;
        (exponent << fraction) | (self.roll() % (1 << fraction))
    }
}

/// What the passes are run over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scene {
    /// Lit in blotches, a fifth of the pixels empty: sums nearly everywhere.
    Rough,
    /// Even light with few holes, as most of a real picture is: the fill of [`Set::Skip`] leaves much of it out.
    Calm,
}

/// The light, the specular light and the depth of a made-up scene: slanted surfaces with steps between them and a sky,
/// lit as `kind` says, and a few pixels that are not finite.
fn scene(kind: Scene, [w, h]: [u32; 2]) -> [Vec<u32>; 3] {
    let mut dice = Dice(0x9e37_79b9);
    // Of how many pixels one is empty, and how many powers of two the light of neighbours is spread over.
    let (empty, unlike) = if kind == Scene::Rough { (5, 3) } else { (60, 1) };
    let (mut light, mut shine, mut depth) = (Vec::new(), Vec::new(), Vec::new());
    for y in 0..h {
        for x in 0..w {
            let surface = (x / 37 + 3 * (y / 23)) % 7;
            let far = if surface == 0 && y < h / 3 { 0.0 } else { 0.02 + surface as f32 * 0.03 + x as f32 * 1e-5 };
            depth.push(f32::to_bits(far));
            let level = 9 + (x / 50 + y / 40) % 8;
            let lit = dice.float(level, unlike, 6) | (dice.float(level, unlike, 6) << 11) | (dice.float(level, unlike, 5) << 22);
            light.push(if dice.one_in(empty) {
                0
            } else if dice.one_in(3000) {
                31 << 6
            } else {
                lit
            });
            let shines = dice.float(level, unlike, 27);
            shine.push(if dice.one_in(empty) { 0 } else { shines });
        }
    }
    [light, shine, depth]
}

fn pitch(width: u32) -> u32 {
    (width * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT)
}

fn room([w, h]: [u32; 2]) -> u64 {
    (u64::from(pitch(w)) * u64::from(h)).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT))
}

fn made(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into an out pointer of ours.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }.expect("a resource");
    made.expect("a resource")
}

fn buffer(device: &ID3D12Device, bytes: u64, kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> (ID3D12Resource, *mut u8) {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let buffer = made(device, kind, &desc, state);
    let mut data = std::ptr::null_mut();
    // SAFETY: a live buffer the processor may map, for as long as it lives.
    unsafe { buffer.Map(0, None, Some(&mut data)) }.expect("a buffer mapped");
    (buffer, data.cast())
}

fn texture(device: &ID3D12Device, [w, h]: [u32; 2], format: DXGI_FORMAT) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(w),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    made(device, D3D12_HEAP_TYPE_DEFAULT, &desc, D3D12_RESOURCE_STATE_COPY_DEST)
}

fn turned(texture: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    }
}

fn whole(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

/// The image at `place` in `buffer`, of images of one size behind each other.
fn placed(buffer: &ID3D12Resource, place: u64, size: [u32; 2], format: DXGI_FORMAT) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: place * room(size),
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: size[0],
                    Height: size[1],
                    Depth: 1,
                    RowPitch: pitch(size[0]),
                },
            },
        },
    }
}

/// How often each set is timed.
const ROUNDS: usize = 48;

/// What a set of passes left: the light, the specular light, and the middle one of its times in microseconds.
type Left = ([Vec<u32>; 2], f64);

/// Runs the two sets over a [`scene`].
fn run(device: &ID3D12Device, kind: Scene, size: [u32; 2], sets: [&[Turn]; 2]) -> [Left; 2] {
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    let formats = [DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32_FLOAT];
    let given = formats.map(|format| texture(device, size, format));
    let pair = || [texture(device, size, formats[0]), texture(device, size, formats[1])];
    let own = [pair(), pair()];
    let (upload, upload_at) = buffer(device, 3 * room(size), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
    let (back, back_at) = buffer(device, 4 * room(size), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    let stamps = 4 * ROUNDS;
    let (times, times_at) = buffer(device, 8 * stamps as u64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
    let [w, h] = size.map(|side| side as usize);
    let row = pitch(size[0]) as usize;
    for (at, image) in scene(kind, size).iter().enumerate() {
        for (y, line) in image.chunks_exact(w).enumerate() {
            // SAFETY: row `y` of image `at`, inside the mapped buffer.
            unsafe {
                let to = upload_at.add(at * room(size) as usize + y * row).cast::<u32>();
                std::ptr::copy_nonoverlapping(line.as_ptr(), to, w);
            }
        }
    }
    let table = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: a live device; everything made here lives past the wait at the end; the mapped ranges are the buffers' own.
    unsafe {
        let views: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: table,
                NumDescriptors: VIEWS as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("a heap of views");
        let step = device.GetDescriptorHandleIncrementSize(table) as usize;
        let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + at * step };
        let gpu =
            |at: usize| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: views.GetGPUDescriptorHandleForHeapStart().ptr + (at * step) as u64 };
        for at in 0..2 {
            device.CreateUnorderedAccessView(&own[0][at], None::<&ID3D12Resource>, None, cpu(PLAIN + at));
            device.CreateUnorderedAccessView(&own[1][at], None::<&ID3D12Resource>, None, cpu(QUICKS + at));
            device.CreateUnorderedAccessView(&given[at], None::<&ID3D12Resource>, None, cpu(GIVEN + at));
        }
        device.CreateShaderResourceView(&given[2], None, cpu(DEPTH));

        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .expect("a queue");
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
        let mut clock: Option<ID3D12QueryHeap> = None;
        let stamped = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: stamps as u32, NodeMask: 0 };
        device.CreateQueryHeap(&stamped, &mut clock).expect("a heap of time stamps");
        let clock = clock.expect("a heap of time stamps");

        let (copied, source, reads, writes) = (
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        for (at, (image, format)) in given.iter().zip(formats).enumerate() {
            list.CopyTextureRegion(&whole(image), 0, 0, 0, &placed(&upload, at as u64, size, format), None);
        }
        list.ResourceBarrier(&[turned(&given[0], copied, source), turned(&given[1], copied, source), turned(&given[2], copied, reads)]);
        for set in &own {
            list.CopyResource(&set[0], &given[0]);
            list.CopyResource(&set[1], &given[1]);
        }
        let mut there = vec![turned(&given[0], source, writes), turned(&given[1], source, writes)];
        there.extend(own.iter().flatten().map(|t| turned(t, copied, writes)));
        list.ResourceBarrier(&there);
        list.SetDescriptorHeaps(&[Some(views.clone())]);
        for round in 0..ROUNDS {
            for (which, set) in sets.iter().enumerate() {
                let stamp = (4 * round + 2 * which) as u32;
                list.EndQuery(&clock, D3D12_QUERY_TYPE_TIMESTAMP, stamp);
                for turn in set.iter() {
                    list.SetComputeRootSignature(&turn.pass.root);
                    list.SetComputeRoot32BitConstants(0, turn.words.len() as u32, turn.words.as_ptr().cast(), 0);
                    for (at, &view) in turn.tables.iter().enumerate() {
                        list.SetComputeRootDescriptorTable(1 + at as u32, gpu(view));
                    }
                    list.SetPipelineState(&turn.pass.pipeline);
                    list.Dispatch(size[0].div_ceil(turn.group), size[1].div_ceil(turn.group), 1);
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                }
                list.EndQuery(&clock, D3D12_QUERY_TYPE_TIMESTAMP, stamp + 1);
            }
        }
        list.ResolveQueryData(&clock, D3D12_QUERY_TYPE_TIMESTAMP, 0, stamps as u32, &times, 0);
        let done: Vec<_> = own.iter().flatten().map(|t| turned(t, writes, source)).collect();
        list.ResourceBarrier(&done);
        for (at, image) in own.iter().flatten().enumerate() {
            list.CopyTextureRegion(&placed(&back, at as u64, size, formats[at % 2]), 0, 0, 0, &whole(image), None);
        }
        list.Close().expect("the list closed");
        queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
        let event = CreateEventW(None, false, false, None).expect("an event");
        queue.Signal(&fence, 1).expect("the fence signalled");
        fence.SetEventOnCompletion(1, event).expect("the fence's event");
        assert_eq!(WaitForSingleObject(event, 60_000).0, 0, "the passes did not finish in 60 s");
        let _ = windows::Win32::Foundation::CloseHandle(event);

        let ticks = queue.GetTimestampFrequency().expect("the clock's rate") as f64;
        let stamped = std::slice::from_raw_parts(times_at.cast::<u64>(), stamps);
        let left = |which: usize| -> Left {
            let image = |at: usize| -> Vec<u32> {
                let first = back_at.add((2 * which + at) * room(size) as usize);
                (0..h).flat_map(|y| std::slice::from_raw_parts(first.add(y * row).cast::<u32>(), w).iter().copied()).collect()
            };
            let took = |round: usize| stamped[4 * round + 2 * which + 1].saturating_sub(stamped[4 * round + 2 * which]);
            let mut took: Vec<u64> = (0..ROUNDS).map(took).collect();
            took.sort_unstable();
            ([image(0), image(1)], took[ROUNDS / 2] as f64 * 1e6 / ticks)
        };
        [left(0), left(1)]
    }
}

/// Both sets over one scene: the first `written` images changed by them, the same bits in both, and the times said.
fn compare(
    device: &ID3D12Device,
    (kind, size): (Scene, [u32; 2]),
    what: &str,
    [plain, quick]: [&[Turn]; 2],
    written: usize,
) {
    let [(was, before), (is, after)] = run(device, kind, size, [plain, quick]);
    let given = scene(kind, size);
    for at in 0..written {
        let changed = was[at].iter().zip(&given[at]).filter(|(a, b)| a != b).count();
        assert!(changed > was[at].len() / 100, "{what} {size:?} image {at}: only {changed} pixels written, a test of nothing");
        let other = was[at].iter().zip(&is[at]).filter(|(a, b)| a != b).count();
        assert_eq!(other, 0, "{what} {size:?} image {at}: pixels that differ, of {changed} written");
    }
    println!("{what} {kind:?} {}x{}: plain {before:.1} us, quick {after:.1} us", size[0], size[1]);
}

#[test]
#[ignore = "requires a hardware D3D12 adapter that reads R11G11B10_FLOAT through unordered access"]
fn the_quick_passes_leave_the_same_images() {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation into an out pointer of ours.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.expect("a device");
    let device = device.expect("a device");
    for size in [[1120, 624], [1119, 625], [1920, 1080]] {
        for kind in [Scene::Rough, Scene::Calm] {
            for set in [Set::Quick, Set::Skip] {
                against_the_plain_set(&device, set, kind, size);
            }
        }
    }
}

/// The same without a card, by the software device, whose times say nothing.
#[test]
fn the_quick_sets_leave_the_same_images_by_the_software_device() {
    let warp = crate::ambient::tests::WarpHarness::new();
    for kind in [Scene::Rough, Scene::Calm] {
        for set in [Set::Quick, Set::Skip] {
            against_the_plain_set(&warp.device, set, kind, [235, 131]);
        }
    }
}

/// The fill and both speck removals of `set` against the plain ones.
fn against_the_plain_set(device: &ID3D12Device, set: Set, kind: Scene, size: [u32; 2]) {
    let turn = |source: &str, entry, words: &[u32], tables: &[usize], group| Turn {
        pass: make_from(device, source, entry).expect("a pass"),
        words: words.to_vec(),
        tables: tables.to_vec(),
        group,
    };
    let [w, h] = size;
    let level = 3;
    let smooth = [w, h, QUICK_REACH, level];
    let plain = [
        turn(&apart(SMOOTH_SOURCE), s!("smooth"), &smooth, &[PLAIN, DEPTH, GIVEN], 8),
        turn(&apart(SMOOTH_PACKED_SOURCE), s!("smooth"), &smooth, &[PLAIN + 1, DEPTH, GIVEN], 8),
    ];
    let both = quick_both_source(set, true);
    let tables = [QUICKS, QUICKS + 1, DEPTH, GIVEN];
    let quick = [turn(&both, s!("fill_both"), &quick_words(size, level), &tables, QUICK_GROUP)];
    compare(device, (kind, size), &format!("fill, {set:?}"), [&plain, &quick], 2);
    for mode in [1, 2] {
        let strong = u32::from(mode == 2);
        let plain = [turn(&apart(DESPECKLE_SOURCE), s!("despeckle"), &[w, h, strong], &[PLAIN, DEPTH, GIVEN], 8)];
        let specks = quick_despeckle_source(set, mode, true);
        let tables = [QUICKS, DEPTH, GIVEN];
        let quick = [turn(&specks, s!("despeckle"), &quick_words(size, strong), &tables, QUICK_GROUP)];
        compare(device, (kind, size), &format!("specks {mode}, {set:?}"), [&plain, &quick], 1);
    }
}
