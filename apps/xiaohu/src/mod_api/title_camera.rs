//! World-camera input and viewport copies, matched to a measured scene draw.
use super::view_epoch;
use std::sync::atomic::{AtomicUsize, Ordering};
use xiaohu_core::mod_api::{PRE_VIEW, TITLE_CAMERA, ViewPose, valid_view_pose};

const BYTES: usize = 0x730;
#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct Record([u32; BYTES / 4]);
#[repr(C, align(16))]
struct Transform([[f32; 4]; 4]);

impl Record {
    fn native(&self) -> Option<ViewPose> {
        let mut p = [0.; 13];
        for row in 0..4 {
            for col in 0..3 {
                p[row * 3 + col] = f32::from_bits(self.0[0xc0 / 4 + row * 4 + col]);
            }
        }
        p[12] = self.scalar(0x6d8);
        (valid_view_pose(&p)
            && self.scalar(0x6d0) > 0.
            && self.scalar(0x6d4).is_finite()
            && self.scalar(0x6d0).is_finite()
            && self.scalar(0x6d4) > 0.
            && self.scalar(0x6d0) != self.scalar(0x6d4)
            && (0.1..10.).contains(&self.scalar(0x6dc)))
        .then_some(p)
    }
    fn scalar(&self, offset: usize) -> f32 {
        f32::from_bits(self.0[offset / 4])
    }
}

impl Transform {
    fn from_pose(p: &ViewPose) -> Option<Self> {
        let mut m = [[0.; 4]; 4];
        for (i, row) in m.iter_mut().enumerate() {
            row[..3].copy_from_slice(&p[i * 3..i * 3 + 3]);
        }
        let mut packed = 0;
        for axis in 0..2 {
            let cell = (m[3][axis] / 32.).trunc();
            if !(i16::MIN as f32..=i16::MAX as f32).contains(&cell) {
                return None;
            }
            packed |= u32::from(cell as i16 as u16) << (16 * axis);
            m[3][axis] -= cell * 32.;
        }
        m[3][3] = f32::from_bits(packed);
        Some(Self(m))
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);
// Target called when `make_viewport` passes through without an editor edit:
// either the retail viewport builder (`base + 0x874e80`) or the F10 FOV hook
// thunk if `xiaohu_hle::fov::install` already redirected `0x4a24896`.
static VIEWPORT_PASSTHROUGH: AtomicUsize = AtomicUsize::new(0);
// Source frame rows are right, forward, up. The viewport builder converts
// them to right, up, back and expands the packed XY cell into world units.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct CameraFrame([u32; 0xb0 / 4]);

impl CameraFrame {
    fn native(&self) -> Option<ViewPose> {
        let mut p = [0.; 13];
        let bits = self.0[15];
        for col in 0..3 {
            p[col] = f32::from_bits(self.0[col]);
            p[3 + col] = f32::from_bits(self.0[8 + col]);
            p[6 + col] = -f32::from_bits(self.0[4 + col]);
            p[9 + col] = f32::from_bits(self.0[12 + col]);
        }
        p[9] += (bits as i16 as f32) * 32.;
        p[10] += ((bits >> 16) as i16 as f32) * 32.;
        p[12] = f32::from_bits(self.0[0x50 / 4]);
        valid_view_pose(&p).then_some(p)
    }

    fn apply(&mut self, pose: &ViewPose) -> Option<()> {
        let t = Transform::from_pose(pose)?.0;
        for col in 0..3 {
            self.0[col] = t[0][col].to_bits();
            self.0[4 + col] = (-t[2][col]).to_bits();
            self.0[8 + col] = t[1][col].to_bits();
        }
        self.0[12..16].copy_from_slice(&t[3].map(f32::to_bits));
        self.0[0x50 / 4] = pose[12].to_bits();
        Some(())
    }
}

fn requested(native: ViewPose) -> Option<(ViewPose, u64)> {
    if !TITLE_CAMERA.load(Ordering::Acquire) || !PRE_VIEW.active() {
        return None;
    }
    let epoch = view_epoch();
    if epoch == 0 {
        return None;
    }
    let pose = xiaohu_gpu::title_camera_pose(xiaohu_gpu::editor_view_frame(), epoch, native)?;
    Some((pose, epoch))
}

unsafe extern "system" fn make_viewport(object: *mut u8, source: *const CameraFrame) -> usize {
    let passthrough: unsafe extern "system" fn(*mut u8, *const CameraFrame) -> usize =
        unsafe { std::mem::transmute(VIEWPORT_PASSTHROUGH.load(Ordering::Acquire)) };
    if !TITLE_CAMERA.load(Ordering::Acquire) || !PRE_VIEW.active() {
        return unsafe { passthrough(object, source) };
    }
    let base = BASE.load(Ordering::Acquire);
    let original: unsafe extern "system" fn(*mut u8, *const CameraFrame) -> usize =
        unsafe { std::mem::transmute(base + 0x874e80) };
    let mut local = unsafe { source.read() };
    let native = local.native().map(|mut pose| {
        if xiaohu_hle::fov::viewport_hook_thunk() != 0 {
            pose[12] = xiaohu_hle::fov::peek_widened(pose[12]);
        }
        pose
    });
    if let Some((pose, epoch)) = native.and_then(requested)
        && local.apply(&pose).is_some()
        && view_epoch() == epoch
    {
        unsafe { original(object, &local) }
    } else {
        unsafe { passthrough(object, source) }
    }
}

fn edit(record: &mut Record, base: usize) -> bool {
    let Some((pose, epoch)) = record.native().and_then(requested) else {
        return false;
    };
    let Some(transform) = Transform::from_pose(&pose) else {
        return false;
    };
    // Both builders use the Windows x64 ABI. The first consumes two aligned,
    // packed transforms synchronously. Equal transforms reset camera motion.
    let build: unsafe extern "system" fn(*mut Record, &Transform, &Transform) =
        unsafe { std::mem::transmute(base + 0x875bc0) };
    let project: unsafe extern "system" fn(*mut Record, f32, f32, f32, f32, u8) =
        unsafe { std::mem::transmute(base + 0x51d15d0) };
    let (aspect, near, far) = (
        record.scalar(0x6dc),
        record.scalar(0x6d0),
        record.scalar(0x6d4),
    );
    unsafe {
        build(record, &transform, &transform);
        project(record, pose[12], aspect, near, far, 1);
    }
    if view_epoch() != epoch {
        return false;
    }
    true
}

unsafe extern "system" fn publish(dst: *mut u8, src: *const u8, size: usize) -> *mut u8 {
    let base = BASE.load(Ordering::Acquire);
    let copy: unsafe extern "system" fn(*mut u8, *const u8, usize) -> *mut u8 =
        unsafe { std::mem::transmute(base + 0x5f40560) };
    if size == BYTES && TITLE_CAMERA.load(Ordering::Acquire) && PRE_VIEW.active() {
        let mut local = Record(unsafe { src.cast::<[u32; BYTES / 4]>().read_unaligned() });
        if edit(&mut local, base) {
            return unsafe { copy(dst, local.0.as_ptr().cast(), size) };
        }
    }
    unsafe { copy(dst, src, size) }
}

// Verify `0x4a24896` is either the unmodified retail `call 0x140874e80` or
// our own F10 FOV hook (`xiaohu_hle::fov::install` runs just before us on
// build 1.0.2.1 and redirects the same call site). Returns the passthrough
// target to call whenever the editor camera is inactive or declined.
fn resolve_viewport_site(
    site: usize,
    bytes: &[u8; 5],
    original_target: usize,
    fov_thunk: usize,
) -> Option<usize> {
    if xiaohu_loader::callhook::is_call_to(bytes, site, original_target) {
        Some(original_target)
    } else if fov_thunk != 0 && xiaohu_loader::callhook::is_call_to(bytes, site, fov_thunk) {
        Some(fov_thunk)
    } else {
        None
    }
}

// Called at attach before title threads run, on a hash-verified image.
pub(super) fn install(base: usize, size: usize) {
    if std::env::var("XIAOHU_EDITOR_TITLE_CAMERA").as_deref() != Ok("1") {
        return;
    }
    const VIEWPORT_SITE: usize = 0x4a24896;
    const VIEWPORT_TARGET: usize = 0x874e80;
    // The old A81B55 publication can be replaced by the 6544D0 fanout.
    // E16929 fills the camera record at object+20. 6544D0 copies +20 into
    // both its persistent per-view records and the active viewport table.
    let copy_sites = [
        (
            0xe16929,
            [0xe8, 0x32, 0x9c, 0x12, 0x05],
            publish as *const () as usize,
        ),
        (
            0x6545a6,
            [0xe8, 0xb5, 0xbf, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x6545c5,
            [0xe8, 0x96, 0xbf, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x654685,
            [0xe8, 0xd6, 0xbe, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x654699,
            [0xe8, 0xc2, 0xbe, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x65475c,
            [0xe8, 0xff, 0xbd, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x654770,
            [0xe8, 0xeb, 0xbd, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x65482e,
            [0xe8, 0x2d, 0xbd, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x654842,
            [0xe8, 0x19, 0xbd, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x654900,
            [0xe8, 0x5b, 0xbc, 0x8e, 0x5],
            publish as *const () as usize,
        ),
        (
            0x654914,
            [0xe8, 0x47, 0xbc, 0x8e, 0x5],
            publish as *const () as usize,
        ),
    ];
    let signatures: &[(usize, &[u8])] = &[
        (0x875bc0, &[0x48, 0x81, 0xec, 0x88, 0, 0, 0]),
        (0x51d15d0, &[0x56, 0x48, 0x83, 0xec, 0x30]),
    ];
    if size <= 0x5f40560 {
        tracing::warn!("editor world camera signatures unavailable");
        return;
    }
    let viewport_bytes: [u8; 5] = unsafe {
        std::slice::from_raw_parts((base + VIEWPORT_SITE) as *const u8, 5)
            .try_into()
            .unwrap()
    };
    let fov_thunk = xiaohu_hle::fov::viewport_hook_thunk();
    let Some(passthrough) = resolve_viewport_site(
        base + VIEWPORT_SITE,
        &viewport_bytes,
        base + VIEWPORT_TARGET,
        fov_thunk,
    ) else {
        tracing::warn!(
            site = format_args!("{VIEWPORT_SITE:#x}"),
            bytes = format_args!("{viewport_bytes:02x?}"),
            "editor world camera signatures unavailable"
        );
        return;
    };
    if !signatures
        .iter()
        .copied()
        .chain(copy_sites.iter().map(|(off, sig, _)| (*off, &sig[..])))
        .all(|(off, expected)| unsafe {
            std::slice::from_raw_parts((base + off) as *const u8, expected.len()) == expected
        })
    {
        tracing::warn!("editor world camera signatures unavailable");
        return;
    }
    BASE.store(base, Ordering::Release);
    VIEWPORT_PASSTHROUGH.store(passthrough, Ordering::Release);
    if let Err(err) = unsafe {
        xiaohu_loader::call_site(
            base + VIEWPORT_SITE,
            &viewport_bytes,
            make_viewport as *const () as usize,
        )
    } {
        tracing::warn!("editor world camera hook unavailable: {err}");
        return;
    }
    for (offset, signature, hook) in copy_sites {
        if let Err(err) = unsafe { xiaohu_loader::call_site(base + offset, &signature, hook) } {
            tracing::warn!("editor world camera hook unavailable: {err}");
            return;
        }
    }
    TITLE_CAMERA.store(true, Ordering::Release);
    tracing::info!(
        chained_fov = passthrough != base + VIEWPORT_TARGET,
        "editor world camera input hooks ready"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_title_frame_roundtrips_axes_world_cells_fov_and_preserves_tail() {
        let mut f = CameraFrame([0x12345678; 44]);
        let pose = [
            0., 1., 0., 0., 0., 1., 1., 0., 0., -2344.75, -5857.5, 11.5, 51.,
        ];
        f.apply(&pose).unwrap();
        assert_eq!(f.native(), Some(pose));
        assert_eq!(f.0[4], (-1f32).to_bits());
        assert_eq!(f.0[3], 0x12345678);
        assert_eq!(f.0[43], 0x12345678);
    }

    #[test]
    fn packed_transform_round_trips_retail_negative_cells() {
        let pose = [
            1., 0., 0., 0., 1., 0., 0., 0., 1., -2392.5527, -5700., 18., 49.55,
        ];
        let transform = Transform::from_pose(&pose).unwrap();
        let [x, y, z, cell] = transform.0[3];
        let bits = cell.to_bits();
        assert_eq!(bits as i16, -74);
        assert_eq!((bits >> 16) as i16, -178);
        assert_eq!(
            [
                x + 32. * (bits as i16 as f32),
                y + 32. * ((bits >> 16) as i16 as f32),
                z
            ],
            pose[9..12]
        );
        let mut outside = pose;
        outside[9] = 1048576.;
        assert!(Transform::from_pose(&outside).is_none());
    }

    #[test]
    fn viewport_site_accepts_retail_call_or_verified_fov_hook_and_rejects_foreign_bytes() {
        let base = 0x1_4000_0000usize;
        let site = base + 0x4a2_4896;
        let orig = base + 0x0087_4e80;
        let retail = [0xe8, 0xe5, 0x05, 0xe5, 0xfb];
        assert_eq!(resolve_viewport_site(site, &retail, orig, 0), Some(orig));
        assert_eq!(
            resolve_viewport_site(site, &retail, orig, base + 0x1234_5000),
            Some(orig)
        );
        let fov_thunk = base + 0x0500_0000;
        let mut hooked = [0xe8, 0, 0, 0, 0];
        let rel = (fov_thunk as i64 - (site + 5) as i64) as i32;
        hooked[1..5].copy_from_slice(&rel.to_le_bytes());
        // Without a verified fov_thunk address, patched bytes must be refused.
        assert_eq!(resolve_viewport_site(site, &hooked, orig, 0), None);
        // With the verified fov_thunk address, chaining succeeds and returns fov_thunk.
        assert_eq!(
            resolve_viewport_site(site, &hooked, orig, fov_thunk),
            Some(fov_thunk)
        );
        // A call to any other target is rejected even when fov_thunk is non-zero.
        assert_eq!(
            resolve_viewport_site(site, &hooked, orig, fov_thunk + 0x10),
            None
        );
        let not_a_call = [0xe9, hooked[1], hooked[2], hooked[3], hooked[4]];
        assert_eq!(
            resolve_viewport_site(site, &not_a_call, orig, fov_thunk),
            None
        );
    }

    #[test]
    fn chained_fov_thunk_and_call_site_passthrough_runs_both_hooks() {
        use std::sync::atomic::AtomicU32;
        static FOV_HITS: AtomicU32 = AtomicU32::new(0);
        static OUTER_HITS: AtomicU32 = AtomicU32::new(0);
        static PASSTHROUGH: AtomicUsize = AtomicUsize::new(0);

        extern "system" fn target(obj: *mut u8, val: *const u32) -> usize {
            (obj as usize) + unsafe { *val } as usize
        }
        unsafe extern "C" fn fake_fov(regs: *mut xiaohu_loader::callhook::Regs) {
            FOV_HITS.fetch_add(1, Ordering::Relaxed);
            let ptr = unsafe { (*regs).rdx } as *mut u32;
            unsafe { *ptr += 10 };
        }
        unsafe extern "system" fn outer(obj: *mut u8, val: *const u32) -> usize {
            OUTER_HITS.fetch_add(1, Ordering::Relaxed);
            let next: unsafe extern "system" fn(*mut u8, *const u32) -> usize =
                unsafe { std::mem::transmute(PASSTHROUGH.load(Ordering::Acquire)) };
            unsafe { next(obj, val) }
        }

        let target_addr = target as *const () as usize;
        // Allocate an executable page near `target` holding `sub rsp,0x28; call target; add rsp,0x28; ret`.
        let page = xiaohu_loader::near_data(target_addr, 4096).unwrap();
        let site = page + 4;
        let rel = (target_addr as i64 - (site + 5) as i64) as i32;
        let mut code = vec![
            0x48, 0x83, 0xec, 0x28, 0xe8, 0, 0, 0, 0, 0x48, 0x83, 0xc4, 0x28, 0xc3,
        ];
        code[5..9].copy_from_slice(&rel.to_le_bytes());
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
            let mut old = 0u32;
            windows_sys::Win32::System::Memory::VirtualProtect(
                page as _,
                4096,
                windows_sys::Win32::System::Memory::PAGE_EXECUTE_READ,
                &mut old,
            );
            windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                page as _,
                code.len(),
            );
        }

        // Step 1: FOV hook installs first via callhook::redirect_call_thunk.
        let fov_thunk =
            unsafe { xiaohu_loader::callhook::redirect_call_thunk(site, target_addr, fake_fov) }
                .unwrap();

        // Step 2: title_camera resolves the patched site and chains in front via call_site.
        let hooked_bytes: [u8; 5] =
            unsafe { std::slice::from_raw_parts(site as *const u8, 5).try_into().unwrap() };
        let passthrough = resolve_viewport_site(site, &hooked_bytes, target_addr, fov_thunk)
            .expect("must accept verified fov thunk");
        assert_eq!(passthrough, fov_thunk);
        PASSTHROUGH.store(passthrough, Ordering::Release);
        unsafe { xiaohu_loader::call_site(site, &hooked_bytes, outer as *const () as usize) }
            .unwrap();

        // Calling the site executes outer -> fov_thunk (adds 10) -> target.
        let caller: extern "system" fn(*mut u8, *const u32) -> usize =
            unsafe { std::mem::transmute(page) };
        let mut arg = 7u32;
        let out = caller(100 as *mut u8, &mut arg as *mut u32 as *const u32);
        assert_eq!(out, 117);
        assert_eq!(arg, 17);
        assert_eq!(OUTER_HITS.load(Ordering::Relaxed), 1);
        assert_eq!(FOV_HITS.load(Ordering::Relaxed), 1);
    }
}
