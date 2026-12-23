//! The passes over a recording of [`crate::refl_record`], off line: to
//! judge and tune them on what a tester's title drew. Not a check: it runs
//! only where asked (`--ignored`), by these variables:
//! - `XIAOHU_REFL_REPLAY`: a text file, a line for each frame in order: the
//!   recording's file, width, height, whether it follows the frame before
//!   (0 or 1), what is known (the shader's `known`), and the camera's 18
//!   numbers, parted by spaces;
//! - `XIAOHU_REFL_REPLAY_OUT`: the folder the images go to
//!   (`<number>.bin`, R9G9B9E5 in 32 bits a pixel, row after row);
//! - `XIAOHU_REFL_REPLAY_MODE`: the mode's number (3, `strong`, unset);
//! - `XIAOHU_REFL_REPLAY_SOURCE`: another file for the shader;
//! - `XIAOHU_REFL_REPLAY_FAST`: 0 for the plain set of the passes, the quick
//!   one unset. The images of the two are the same to the bit (NVIDIA, 23 Dec
//!   2026).

use super::*;

/// The recording's planes, in its order (four bytes a pixel, after 256).
const PLANES: [DXGI_FORMAT; 4] =
    [DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, PACKED];
const HEAD: usize = 256;
/// Views of a turn: the four images read, then as [`after`] sets them.
const VIEWS: usize = 4 + SLOTS;

struct Line {
    file: String,
    size: [u32; 2],
    follows: bool,
    known: u32,
    camera: Camera,
}

fn line(text: &str) -> Line {
    let words: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(words.len(), 5 + 18, "{text}");
    let number = |at: usize| words[at].parse::<u32>().expect("a number");
    let real = |at: usize| words[5 + at].parse::<f32>().expect("a number");
    Line {
        file: words[0].to_owned(),
        size: [number(1), number(2)],
        follows: number(3) != 0,
        known: number(4),
        camera: Camera {
            linear_z: [real(0), real(1)],
            rows: std::array::from_fn(|r| std::array::from_fn(|c| real(2 + 4 * r + c))),
            lens: std::array::from_fn(|c| real(14 + c)),
        },
    }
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
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    // SAFETY: plain creation and mapping, into out pointers of ours.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made).expect("a buffer");
        let made = made.expect("a buffer");
        made.Map(0, None, Some(&mut data)).expect("a buffer mapped");
        (made, data.cast())
    }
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
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation into an out pointer of ours.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }
        .expect("a texture");
    made.expect("a texture")
}

fn barrier(texture: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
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

fn part(buffer: &ID3D12Resource, offset: u64, [w, h]: [u32; 2], format: DXGI_FORMAT) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: offset,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: w, Height: h, Depth: 1, RowPitch: pitch(w) },
            },
        },
    }
}

fn pitch(width: u32) -> u32 {
    (width * 4).next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT)
}

/// Bytes a plane takes in the upload buffer.
fn room([w, h]: [u32; 2]) -> u64 {
    (u64::from(pitch(w)) * u64::from(h)).next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT))
}

#[test]
#[ignore = "needs a recording, named by XIAOHU_REFL_REPLAY"]
fn replay() {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let out = std::path::PathBuf::from(var("XIAOHU_REFL_REPLAY_OUT"));
    std::fs::create_dir_all(&out).expect("the folder for the images");
    let mode = std::env::var("XIAOHU_REFL_REPLAY_MODE").map_or(Mode::Strong as u32, |m| m.parse().expect("a mode's number"));
    let strong = usize::from(mode >= Mode::Strong as u32);
    let source = std::env::var("XIAOHU_REFL_REPLAY_SOURCE")
        .map_or(SHADER.to_owned(), |path| std::fs::read_to_string(path).expect("the shader's file"));
    let frames = std::fs::read_to_string(var("XIAOHU_REFL_REPLAY")).expect("the list of frames");
    let frames: Vec<Line> = frames.lines().filter(|l| !l.trim().is_empty()).map(line).collect();
    let size = frames.first().expect("a frame").size;
    let halved = [size[0].div_ceil(2), size[1].div_ceil(2)];

    let mut device: Option<ID3D12Device> = None;
    // SAFETY: plain creation into an out pointer of ours.
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.expect("a device");
    let device = device.expect("a device");
    let set = if std::env::var("XIAOHU_REFL_REPLAY_FAST").is_ok_and(|v| v == "0") { Set::Plain } else { Set::Quick };
    let quick = set == Set::Quick;
    let pass = make(&device, &source, set).expect("the passes");
    let given = PLANES.map(|format| texture(&device, size, format));
    let lengths = texture(&device, halved, DXGI_FORMAT_R32_FLOAT);
    let textures = Textures::make(&device, size, true).expect("a history");
    let noise = textures.noise.as_ref().expect("made for strong");
    let (upload, upload_at) =
        buffer(&device, 4 * room(size) + room(halved), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
    let (back, back_at) = buffer(&device, room(size), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: a live device; everything made here lives to the end of the
    // test, past each frame's wait; the mapped ranges are the buffers' own.
    unsafe {
        let views: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: 2 * VIEWS as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .expect("a heap of views");
        let step = device.GetDescriptorHandleIncrementSize(kind) as usize;
        let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.GetCPUDescriptorHandleForHeapStart().ptr + at * step };
        let gpu =
            |at: usize| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: views.GetGPUDescriptorHandleForHeapStart().ptr + (at * step) as u64 };
        let read = |t: &ID3D12Resource, format, at| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            device.CreateShaderResourceView(t, Some(&desc), cpu(at));
        };
        let write = |t: &ID3D12Resource, format, at| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
            };
            device.CreateUnorderedAccessView(t, None::<&ID3D12Resource>, Some(&desc), cpu(at));
        };
        for old in 0..2 {
            let (at, new) = (old * VIEWS, 1 - old);
            for n in 0..3 {
                read(&given[n], PLANES[n], at + n);
            }
            read(&lengths, DXGI_FORMAT_R32_FLOAT, at + 3);
            write(&given[3], PACKED, at + 4);
            read(&textures.colour[old], COLOUR, at + 5);
            if quick { read(&textures.meta[old], META, at + 6) } else { write(&textures.meta[old], META, at + 6) }
            write(&textures.colour[new], COLOUR, at + 7);
            write(&textures.meta[new], META, at + 8);
            write(&textures.kept, PACKED, at + 9);
            if quick { read(&noise[old], META, at + 10) } else { write(&noise[old], META, at + 10) }
            write(&noise[new], META, at + 11);
            read(&textures.kept, PACKED, at + 12);
        }
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
            .expect("a queue");
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
        list.Close().expect("the list closed");
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
        let event = CreateEventW(None, false, false, None).expect("an event");

        for (number, frame) in frames.iter().enumerate() {
            assert_eq!(frame.size, size, "{}", frame.file);
            let bytes = std::fs::read(&frame.file).expect("the frame's file");
            let mut from = HEAD;
            let mut put = |[w, h]: [u32; 2], to: u64| {
                for row in 0..h as usize {
                    let line = &bytes[from..from + w as usize * 4];
                    let at = upload_at.add(to as usize + row * pitch(w) as usize);
                    std::ptr::copy_nonoverlapping(line.as_ptr(), at, line.len());
                    from += line.len();
                }
            };
            for n in 0..4 {
                put(size, n * room(size));
            }
            put(halved, 4 * room(size));

            allocator.Reset().expect("the allocator reset");
            list.Reset(&allocator, None).expect("the list reset");
            for (n, (texture, format)) in given.iter().zip(PLANES).enumerate() {
                list.CopyTextureRegion(&whole(texture), 0, 0, 0, &part(&upload, n as u64 * room(size), size, format), None);
            }
            let halves = part(&upload, 4 * room(size), halved, DXGI_FORMAT_R32_FLOAT);
            list.CopyTextureRegion(&whole(&lengths), 0, 0, 0, &halves, None);
            let old = number % 2;
            let (copied, reads, writes, rest) = (
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            );
            // (The copies' targets left the common state by themselves.)
            let mut there: Vec<_> = given[..3].iter().chain([&lengths]).map(|t| barrier(t, copied, reads)).collect();
            there.push(barrier(&given[3], copied, writes));
            // What of ours a pass only reads, and what it writes: `kept` first.
            let mut only_read = vec![&textures.colour[old]];
            let mut written = vec![&textures.kept, &textures.colour[1 - old], &textures.meta[1 - old], &noise[1 - old]];
            let also = if quick { &mut only_read } else { &mut written };
            also.extend([&textures.meta[old], &noise[old]]);
            there.extend(only_read.iter().map(|t| barrier(t, rest, reads)));
            there.extend(written.iter().map(|t| barrier(t, rest, writes)));
            list.ResourceBarrier(&there);
            let constants = Constants {
                size,
                follows: u32::from(frame.follows),
                channel: 0,
                known: frame.known,
                mode,
                camera: frame.camera,
            };
            list.SetDescriptorHeaps(&[Some(views.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
            let tables = if quick { VIEWS } else { VIEWS - 1 };
            for table in 0..tables {
                list.SetComputeRootDescriptorTable(1 + table as u32, gpu(old * VIEWS + table));
            }
            let (main, copy) = ((&pass.calm[strong], set.group()), (&pass.copy[strong], 8));
            let order = if quick { [copy, main] } else { [main, copy] };
            for (at, (pipeline, group)) in order.into_iter().enumerate() {
                list.SetPipelineState(pipeline);
                list.Dispatch(size[0].div_ceil(group), size[1].div_ceil(group), 1);
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() }]);
                if quick && at == 0 {
                    list.ResourceBarrier(&[barrier(&textures.kept, writes, reads)]);
                }
            }
            let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
            list.ResourceBarrier(&[barrier(&given[3], writes, source)]);
            list.CopyTextureRegion(&part(&back, 0, size, PACKED), 0, 0, 0, &whole(&given[3]), None);
            if quick {
                only_read.push(written.remove(0));
            }
            let mut again: Vec<_> = given[..3].iter().chain([&lengths]).chain(only_read).map(|t| barrier(t, reads, rest)).collect();
            again.push(barrier(&given[3], source, rest));
            again.extend(written.iter().map(|t| barrier(t, writes, rest)));
            list.ResourceBarrier(&again);
            list.Close().expect("the list closed");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            let value = number as u64 + 1;
            queue.Signal(&fence, value).expect("the fence signalled");
            fence.SetEventOnCompletion(value, event).expect("the fence's event");
            assert_eq!(WaitForSingleObject(event, 30_000).0, 0, "frame {number} did not finish in 30 s");

            let mut image = Vec::with_capacity(size[0] as usize * size[1] as usize * 4);
            for row in 0..size[1] as usize {
                let at = back_at.add(row * pitch(size[0]) as usize);
                image.extend_from_slice(std::slice::from_raw_parts(at, size[0] as usize * 4));
            }
            std::fs::write(out.join(format!("{number:03}.bin")), image).expect("the image written");
        }
        let _ = windows::Win32::Foundation::CloseHandle(event);
    }
    println!("{} frames of {}x{} in {}", frames.len(), size[0], size[1], out.display());
}
