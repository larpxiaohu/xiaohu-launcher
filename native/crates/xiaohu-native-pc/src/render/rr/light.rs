//! The picture as the library gets it while the reflections are raw: without values no light has, and with a mask of the points whose earlier frames it
//! should not trust (`shaders/rr_light.hlsl`). From NOTICE#05 v0.8.1 and NOTICE#04, whose raw reflections are by Beer (GPL-3.0-or-later).
use super::*;

const PROGRAM: &[u8] = include_bytes!("../../../shaders/rr_light.dxil");
pub(super) const FORMATS: [DXGI_FORMAT; 2] = [DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8_UNORM];

#[derive(Default)]
struct Kept {
    pass: Option<Pass>,
    /// The picture and the mask, of this size.
    made: Option<([u32; 2], [ID3D12Resource; 2])>,
    /// Those that lists on their way may still use.
    left: Vec<(Instant, [ID3D12Resource; 2])>,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Option<Kept>> = Mutex::new(None);

/// All there are ([`super::takes`]).
pub(super) fn takes() -> Vec<ID3D12Resource> {
    let all = super::super::reset::at_once(&KEPT, |kept| {
        kept.iter_mut().flat_map(|kept| kept.made.take().map(|m| m.1).into_iter().chain(kept.left.drain(..).map(|(_, old)| old))).flatten().collect::<Vec<_>>()
    });
    all.unwrap_or_default()
}

/// The two join those that lists on their way may still use ([`super::rests`]). Nothing: a recorder has them just now.
pub(super) fn leave(now: Instant) -> Option<()> {
    super::super::reset::at_once(&KEPT, |kept| {
        let Some(kept) = kept else { return };
        let old = kept.made.take().map(|made| (now, made.1));
        kept.left.extend(old);
    })
}

/// Of those, the ones that no list can use any more, to be let go of outside the lock.
pub(super) fn go(now: Instant) -> Option<Vec<ID3D12Resource>> {
    super::super::reset::at_once(&KEPT, |kept| {
        let Some(kept) = kept else { return Vec::new() };
        let (gone, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut kept.left).into_iter().partition(|(since, _)| now.saturating_duration_since(*since) >= LEFT_FOR);
        kept.left = stay;
        gone.into_iter().flat_map(|(_, old)| old).collect()
    })
}

/// In-flight `rr_light.hlsl` dispatch whose `Written/Read -> Home` barriers are deferred until the end of the wave.
pub(super) struct Pending {
    pub(super) made: [ID3D12Resource; 2],
    color: ID3D12Resource,
    mask: Option<ID3D12Resource>,
}

impl Pending {
    pub(super) fn push_finish<'a>(&'a self, out: &mut Vec<(&'a ID3D12Resource, Is, Is)>) {
        out.push((&self.made[0], Is::Written, Is::Home));
        out.push((&self.made[1], Is::Written, Is::Home));
        out.push((&self.color, Is::Read, Is::Home));
        if let Some(mask) = &self.mask {
            out.push((mask, Is::Read, Is::Home));
        }
    }
}

fn prepare<'a>(kept: &'a mut Kept, device: &ID3D12Device, size: [u32; 2]) -> Result<(&'a mut Pass, &'a [ID3D12Resource; 2]), String> {
    kept.left.retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
    if kept.made.as_ref().is_some_and(|m| m.0 != size) {
        kept.left.extend(kept.made.take().map(|m| (Instant::now(), m.1)));
    }
    if kept.made.is_none() {
        let [picture, trust] = FORMATS.map(|f| texture(device, size, f));
        kept.made = Some((size, [picture?, trust?]));
    }
    if kept.pass.is_none() {
        kept.pass = Some(Pass::new(device, PROGRAM, 3, 2, 2)?);
    }
    let (Some(pass), Some((_, made))) = (&mut kept.pass, &kept.made) else { return Err("no picture for it".into()) };
    Ok((pass, made))
}

/// Dispatches `rr_light.hlsl` with batched start barriers, deferring its end barriers so it overlaps with guides/objects.
pub(super) fn dispatch_lean(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, color: Seen, mask: Option<Seen>, size: [u32; 2]) -> Result<Pending, String> {
    let mut kept = held(&KEPT);
    LIGHT_REST.used.store(true, std::sync::atomic::Ordering::Relaxed);
    let kept = kept.get_or_insert_default();
    let (pass, made) = prepare(kept, device, size)?;
    clock::part("the picture without sparks");
    let mut start = Vec::with_capacity(4);
    start.push((color.0, Is::Home, Is::Read));
    if let Some(m) = mask {
        start.push((m.0, Is::Home, Is::Read));
    }
    start.push((&made[0], Is::Home, Is::Written));
    start.push((&made[1], Is::Home, Is::Written));
    barriers(list, &start, &[]);
    let reads = [Some(color), mask];
    let writes = [0, 1].map(|i| (&made[i], FORMATS[i]));
    pass.run(device, list, &[size[0], size[1], u32::from(mask.is_some())], &reads, &writes, size.map(|s| s.div_ceil(8)));
    Ok(Pending { made: made.clone(), color: color.0.clone(), mask: mask.map(|m| m.0.clone()) })
}

/// Records what makes the two of the engine's picture, and of its mask if it has one, all of which are at home, before and after.
pub(super) fn record(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, color: Seen, mask: Option<Seen>, size: [u32; 2]) -> Result<[ID3D12Resource; 2], String> {
    let mut kept = held(&KEPT);
    // (Behind the lock, as with the guides.)
    LIGHT_REST.used.store(true, std::sync::atomic::Ordering::Relaxed);
    let kept = kept.get_or_insert_default();
    let (pass, made) = prepare(kept, device, size)?;
    clock::part("the picture without sparks");
    let reads = [Some(color), mask];
    reads.iter().flatten().for_each(|t| turn(list, t.0, Is::Home, Is::Read));
    made.iter().for_each(|t| turn(list, t, Is::Home, Is::Written));
    let writes = [0, 1].map(|i| (&made[i], FORMATS[i]));
    pass.run(device, list, &[size[0], size[1], u32::from(mask.is_some())], &reads, &writes, size.map(|s| s.div_ceil(8)));
    made.iter().for_each(|t| turn(list, t, Is::Written, Is::Home));
    reads.iter().flatten().for_each(|t| turn(list, t.0, Is::Read, Is::Home));
    Ok(made.clone())
}
