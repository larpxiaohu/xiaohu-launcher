//! Windows process-loopback audio tap for the replay editor. The process filter
//! includes the game's render clients across endpoints (including spatial audio).
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{HRESULT, Interface, Ref, Result, implement};
use xiaohu_core::mod_api::{AUDIO, Audio, timestamp_ns};

type Worker = (Arc<AtomicBool>, std::thread::JoinHandle<()>);
static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
pub fn start() {
    let mut worker = WORKER.lock().unwrap();
    if worker
        .as_ref()
        .is_some_and(|(_, thread)| !thread.is_finished())
    {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    match std::thread::Builder::new()
        .name("mod-audio-loopback".into())
        .spawn(move || {
            // COM is initialized and uninitialized on this worker, outside the mod loader.
            let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if init.is_err() {
                tracing::warn!("mod audio loopback COM initialization failed: {init:?}");
                return;
            }
            if let Err(err) = unsafe { capture(&cancel) } {
                tracing::warn!("mod audio process loopback unavailable: {err}");
            }
            unsafe { CoUninitialize() };
        }) {
        Ok(thread) => *worker = Some((stop, thread)),
        Err(err) => tracing::warn!("mod audio thread unavailable: {err}"),
    }
}
pub fn stop() {
    let worker = WORKER.lock().unwrap().take();
    if let Some((stop, thread)) = worker {
        stop.store(true, Ordering::Release);
        let _ = thread.join();
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Completion(mpsc::SyncSender<()>);
impl IActivateAudioInterfaceCompletionHandler_Impl for Completion_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

/// `params` as Windows takes them. Never dropped: a `PROPVARIANT` frees the
/// memory its blob points at, and that is the caller's own variable here.
fn activation(params: &mut AUDIOCLIENT_ACTIVATION_PARAMS) -> ManuallyDrop<PROPVARIANT> {
    ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of_val(params) as u32,
                        pBlobData: std::ptr::from_mut(params).cast(),
                    },
                },
                ..Default::default()
            }),
        },
    })
}

#[cfg(test)]
#[test]
fn the_activation_parameters_are_not_freed() {
    fn freed_at_the_end<T>(_: &T) -> bool {
        std::mem::needs_drop::<T>()
    }
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS::default();
    let at = std::ptr::from_mut(&mut params).cast();
    let variant = activation(&mut params);
    assert!(freed_at_the_end(&PROPVARIANT::default()));
    assert!(!freed_at_the_end(&variant));
    // SAFETY: a blob was just put in.
    let blob = unsafe { variant.Anonymous.Anonymous.Anonymous.blob };
    assert_eq!(blob.pBlobData, at);
    assert_eq!(blob.cbSize as usize, size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>());
}

unsafe fn capture(stop: &AtomicBool) -> Result<()> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: std::process::id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let variant = activation(&mut params);
    let (sent, ready) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Completion(sent).into();
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*variant),
            &handler,
        )?
    };
    ready
        .recv_timeout(Duration::from_secs(8))
        .map_err(|_| windows_core::Error::new(E_FAIL, "process loopback activation timed out"))?;
    let mut status = HRESULT(0);
    let mut interface = None;
    unsafe { operation.GetActivateResult(&mut status, &mut interface)? };
    status.ok()?;
    let client: IAudioClient = interface.ok_or(E_FAIL)?.cast()?;
    let format = WAVEFORMATEX {
        wFormatTag: 1,
        nChannels: 2,
        nSamplesPerSec: 48000,
        nAvgBytesPerSec: 192000,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            200000,
            0,
            &format,
            None,
        )?;
        let capture: IAudioCaptureClient = client.GetService()?;
        use windows_sys::Win32::System::Performance::{
            QueryPerformanceCounter, QueryPerformanceFrequency,
        };
        let mut frequency = 0;
        QueryPerformanceFrequency(&mut frequency);
        client.Start()?;
        while !stop.load(Ordering::Acquire) {
            if capture.GetNextPacketSize()? == 0 {
                std::thread::sleep(Duration::from_millis(4));
                continue;
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
            let mut qpc = 0;
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
            let mut now = 0;
            QueryPerformanceCounter(&mut now);
            let received = timestamp_ns();
            let timestamp =
                if frequency > 0 && flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0 {
                    let now_ns = (i128::from(now) * 1_000_000_000 / i128::from(frequency)) as u64;
                    received.saturating_sub(now_ns.saturating_sub(qpc.saturating_mul(100)))
                } else {
                    received
                };
            let packet = Audio {
                samples: if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    std::ptr::null()
                } else {
                    data.cast()
                },
                frames,
                rate: 48000,
                channels: 2,
                block_align: 4,
                bits: 16,
                format: 1,
                timestamp_ns: timestamp,
            };
            AUDIO.dispatch(&packet);
            capture.ReleaseBuffer(frames)?;
        }
        client.Stop()?;
    }
    Ok(())
}
