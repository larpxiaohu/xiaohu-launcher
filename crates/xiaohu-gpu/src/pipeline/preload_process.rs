//! Offline Intel compiler processes. Only the coordinator opens the pipeline cache.
//! The request carries a frozen catalog record and its shader containers. The
//! child resolves its own root signature and asks for cached bytes by final key.
use super::*;
use crate::pipeline::{blobs, created};
use anyhow::{Context, Result, bail, ensure};
use std::cell::{Cell, RefCell};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use windows::Win32::Graphics::Direct3D12::ID3D12PipelineState;

const LIMIT: usize = 128 << 20;
const TIMEOUT: Duration = Duration::from_secs(180);
const PREFIX: &str = "@intel-preload ";
thread_local! {
    static CHILD: Cell<bool> = const { Cell::new(false) };
    static OUTPUT: RefCell<Option<Record>> = const { RefCell::new(None) };
}
pub(in crate::pipeline) fn child_active() -> bool {
    CHILD.get()
}

struct Record {
    key: [u8; 16],
    loaded: bool,
    data: Vec<u8>,
}

fn put(w: &mut impl Write, bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() <= LIMIT, "oversize preload frame");
    w.write_all(&(bytes.len() as u32).to_le_bytes())?;
    w.write_all(bytes)?;
    Ok(())
}

fn get(r: &mut impl Read) -> Result<Vec<u8>> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    ensure!(len <= LIMIT, "oversize preload frame");
    let mut buf = vec![0; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

fn scope() -> Result<String> {
    let host = crate::host::host().context("no D3D12 device")?;
    // SAFETY: the device is alive for the duration of this process.
    let luid = unsafe { host.device.GetAdapterLuid() };
    Ok(format!(
        "{} {} {}",
        luid.HighPart,
        luid.LowPart,
        blake3::Hash::from_bytes(blobs::warm_map_fingerprint()).to_hex()
    ))
}

pub(in crate::pipeline) fn child_create(
    key: [u8; 16],
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    // No pipeline directory is installed in this process. Ask the sole cache
    // owner, including on the second rectangle attempt whose key can differ.
    let input = (|| -> Result<Vec<u8>> {
        let mut out = io::stdout().lock();
        writeln!(out, "{PREFIX}lookup")?;
        out.write_all(&key)?;
        out.flush()?;
        get(&mut io::stdin().lock())
    })();
    let input =
        input.map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
    if !input.is_empty()
        && let Ok(pso) = create(Some(&input))
    {
        OUTPUT.replace(Some(Record {
            key,
            loaded: true,
            data: Vec::new(),
        }));
        return Ok(pso);
    }
    let pso = create(None)?;
    // SAFETY: GetCachedBlob returns owned bytes, copied before release.
    let data = unsafe {
        let blob = pso.GetCachedBlob()?;
        let size = blob.GetBufferSize();
        if size == 0 || size > LIMIT - 32 {
            return Err(windows::Win32::Foundation::E_FAIL.into());
        }
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast(), size);
        Arc::try_unwrap(blobs::build_record(bytes)).expect("new record")
    };
    OUTPUT.replace(Some(Record {
        key,
        loaded: false,
        data,
    }));
    Ok(pso)
}

pub fn run_child(shaders: PathBuf) -> Result<()> {
    let host = crate::host::host().context("child D3D12 device")?;
    crate::descriptor::host::probe_view_limit();
    ensure!(
        intel_preload_processes().is_some_and(|n| n > 1),
        "Intel preload child disabled"
    );
    crate::shader_cache::preload_reader(shaders);
    CHILD.set(true);
    println!("{PREFIX}ready {}", scope()?);
    io::stdout().flush()?;
    loop {
        let mut input = io::stdin().lock();
        let mut quad = [0];
        if input.read(&mut quad)? == 0 {
            return Ok(());
        }
        ensure!(quad[0] <= 1, "invalid variant");
        let body = get(&mut input)?;
        let listed = created::decode_body(&body).context("invalid recipe")?;
        let mut stages = Vec::new();
        for &(stage, hash) in listed.shaders() {
            let container = get(&mut input)?;
            let full = blake3::hash(&container);
            ensure!(
                created::short_hash(full) == hash,
                "shader container mismatch"
            );
            stages.push(crate::pipeline::shader_hashed(stage, &container, full));
        }
        drop(input);
        let graphics = listed.graphics();
        let base = listed.key_with(Err(graphics.as_ref().map_or("", |g| g.key_str())));
        let key = if quad[0] == 1 { quad_key(&base) } else { base };
        OUTPUT.replace(None);
        let ok = HostPipeline::preload_one_pinned(
            &stages,
            graphics.as_deref(),
            quad[0] == 1,
            &key,
            false,
        )
        .0;
        let mut out = io::stdout().lock();
        // SAFETY: querying the child's own live device.
        if unsafe { host.device.GetDeviceRemovedReason() }.is_err() {
            writeln!(out, "{PREFIX}removed")?;
            out.flush()?;
            bail!("preload device removed");
        }
        if let Some(record) = OUTPUT.take().filter(|_| ok) {
            writeln!(out, "{PREFIX}record {key}")?;
            out.write_all(&record.key)?;
            out.write_all(&[u8::from(record.loaded)])?;
            put(&mut out, &record.data)?;
        } else {
            writeln!(out, "{PREFIX}failed {key}")?;
        }
        out.flush()?;
    }
}

struct Work {
    pending: Arc<Pending>,
    body: Vec<u8>,
    expected: Option<[u8; 16]>,
}
enum Reply {
    Ready,
    Finished(Option<(Record, bool)>),
    Removed,
}
type Response = Result<Reply, String>;

fn line(r: &mut impl BufRead) -> Result<String> {
    loop {
        let mut s = String::new();
        ensure!(r.read_line(&mut s)? != 0, "child pipe closed");
        if let Some(cmd) = s.trim_end().strip_prefix(PREFIX) {
            return Ok(cmd.to_owned());
        }
    }
}

fn exchange(
    mut w: impl Write,
    mut r: impl BufRead,
    jobs: Receiver<Work>,
    tx: &Sender<Response>,
    identity: &str,
) -> Result<()> {
    ensure!(
        line(&mut r)? == format!("ready {identity}"),
        "child adapter or shader fingerprint mismatch"
    );
    tx.send(Ok(Reply::Ready))?;
    for job in jobs {
        w.write_all(&[u8::from(job.pending.base.is_some())])?;
        put(&mut w, &job.body)?;
        for shader in &job.pending.shaders {
            put(&mut w, &shader.container)?;
        }
        w.flush()?;
        let mut last = None;
        loop {
            let cmd = line(&mut r)?;
            if cmd == "lookup" {
                let mut key = [0; 16];
                r.read_exact(&mut key)?;
                // The first name shows that the child names as its parent does. One after it is
                // the pipeline made in another way, the first one refused (a replaced program's
                // own translation): a name the parent does not know before.
                ensure!(
                    last.is_some() || job.expected.is_none_or(|want| want == key),
                    "child descriptor key mismatch"
                );
                let (cached, replace) = blobs::preload_input(&key);
                put(&mut w, cached.as_deref().unwrap_or_default())?;
                w.flush()?;
                last = Some((key, replace));
            } else if cmd == format!("record {}", job.pending.key()) {
                let mut key = [0; 16];
                let mut loaded = [0];
                r.read_exact(&mut key)?;
                r.read_exact(&mut loaded)?;
                let data = get(&mut r)?;
                let (seen, replace) = last.context("missing descriptor lookup")?;
                ensure!(seen == key, "unexpected returned blob key");
                let loaded = match loaded[0] {
                    0 => {
                        ensure!(
                            blobs::validate_record(&data, None),
                            "invalid child blob digest"
                        );
                        false
                    }
                    1 => {
                        ensure!(replace && data.is_empty(), "invalid cached result");
                        true
                    }
                    _ => bail!("invalid child result"),
                };
                tx.send(Ok(Reply::Finished(Some((
                    Record { key, loaded, data },
                    replace,
                )))))?;
                break;
            } else if cmd == format!("failed {}", job.pending.key()) {
                tx.send(Ok(Reply::Finished(None)))?;
                break;
            } else if cmd == "removed" {
                tx.send(Ok(Reply::Removed))?;
                return Ok(());
            } else {
                bail!("unexpected child response: {cmd}");
            }
        }
    }
    Ok(())
}

struct Lane {
    process: Child,
    jobs: Sender<Work>,
    replies: Receiver<Response>,
}

impl Drop for Lane {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        let mut memory = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: process owns the handle and the output has the advertised size.
        if unsafe { K32GetProcessMemoryInfo(self.process.as_raw_handle(), &mut memory, size) } != 0
        {
            println!(
                "[preload] child PID {} peak commit {} MiB",
                self.process.id(),
                memory.PeakPagefileUsage >> 20
            );
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Lane {
    fn start(cancel: &dyn Fn() -> bool) -> Result<Self> {
        let identity = scope()?;
        let mut process = Command::new(std::env::current_exe()?)
            .arg("preload")
            .arg("--used")
            // Whose `settings.ini` the shaders follow, as here.
            .args(crate::pipeline::archive::given_game_dir())
            .env("XIAOHU_INTERNAL_PRELOAD_CHILD", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = process.stdin.take().context("child stdin")?;
        let output = process.stdout.take().context("child stdout")?;
        let (send, jobs) = mpsc::channel();
        let (tx, replies) = mpsc::channel();
        std::thread::spawn(move || {
            if let Err(e) = exchange(input, BufReader::new(output), jobs, &tx, &identity) {
                let _ = tx.send(Err(e.to_string()));
            }
        });
        let lane = Self {
            process,
            jobs: send,
            replies,
        };
        ensure!(
            matches!(lane.wait(cancel)?, Reply::Ready),
            "child startup failed"
        );
        println!(
            "[preload] Intel compiler child PID {} ready",
            lane.process.id()
        );
        Ok(lane)
    }

    fn wait(&self, cancel: &dyn Fn() -> bool) -> Result<Reply> {
        let start = Instant::now();
        loop {
            ensure!(!cancel(), "preload cancelled");
            ensure!(start.elapsed() < TIMEOUT, "child timed out");
            match self.replies.recv_timeout(Duration::from_millis(100)) {
                Ok(reply) => return reply.map_err(anyhow::Error::msg),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(e) => return Err(e.into()),
            }
        }
    }
}

pub(super) struct Pool<'a> {
    lanes: Vec<Option<Lane>>,
    recipes: &'a HashMap<String, (usize, usize)>,
    bytes: &'a [u8],
}

impl<'a> Pool<'a> {
    pub(super) fn new(
        n: usize,
        recipes: &'a HashMap<String, (usize, usize)>,
        bytes: &'a [u8],
    ) -> Self {
        Self {
            lanes: (0..n).map(|_| None).collect(),
            recipes,
            bytes,
        }
    }

    pub(super) fn execute(
        &mut self,
        stage: PreparedPreloadStage,
        built: &mut HashSet<[u8; 16]>,
        done: &AtomicUsize,
        failed: &AtomicUsize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        crate::shader_cache::flush_writer();
        let mut manifest = VecDeque::new();
        if self.lanes.len() > 1
            && host_memory_status().is_some_and(|(_, phys, commit)| phys.min(commit) < (2 << 30))
        {
            println!(
                "[preload] less than 2 GiB available for workers; using one isolated compiler"
            );
            self.lanes.truncate(1);
        }
        while let Some((group, shared)) = stage.scheduler.pop(cancel) {
            manifest.extend(group.items);
            // Reproduce the serial scheduler's shared-stage priority. Child PSOs
            // live in different devices, so this scheduling pin holds no COM object.
            stage
                .scheduler
                .finish(shared, Some(Arc::new(PinnedPso(None))));
        }
        let mut busy = VecDeque::new();
        let total = manifest.len();
        let began = Instant::now();
        let mut progress = Instant::now();
        while (!manifest.is_empty() || !busy.is_empty()) && !cancel() {
            while busy.len() < self.lanes.len() && !manifest.is_empty() && !cancel() {
                let item = manifest.pop_front().unwrap();
                let idx = (total - manifest.len() - 1) % self.lanes.len();
                if self.lanes[idx].is_none() {
                    match Lane::start(cancel) {
                        Ok(lane) => self.lanes[idx] = Some(lane),
                        Err(_) if cancel() => return Ok(()),
                        Err(e) => return Err(format!("cannot start Intel preload worker: {e}")),
                    }
                }
                let lane = self.lanes[idx].as_ref().unwrap();
                let base = item.pending.base.as_ref().unwrap_or(&item.pending);
                let &(start, len) = self
                    .recipes
                    .get(base.key())
                    .ok_or("missing frozen recipe")?;
                let job = Work {
                    pending: item.pending.clone(),
                    body: self.bytes[start..start + len].to_vec(),
                    expected: item.blob_key,
                };
                // A dead pipe is also reported by the response channel.
                let _ = lane.jobs.send(job);
                busy.push_back((idx, item));
            }
            let Some((idx, item)) = busy.pop_front() else {
                break;
            };
            let lane = self.lanes[idx].as_ref().unwrap();
            let reply = lane.wait(cancel);
            // A fail-fast device loss can close the pipe before the explicit
            // "removed" frame. Its exit code identifies that case on Windows.
            let reply = if reply.is_err()
                && self.lanes[idx]
                    .as_mut()
                    .and_then(|lane| lane.process.try_wait().ok().flatten())
                    .and_then(|status| status.code())
                    .is_some_and(|code| matches!(code as u32, 0x887a0005..=0x887a0007))
            {
                Ok(Reply::Removed)
            } else {
                reply
            };
            let result = match reply {
                Ok(Reply::Finished(result)) => result,
                Ok(Reply::Removed) => {
                    eprintln!(
                        "[preload] device removed at {}; stopping siblings and reopening one compiler for the remaining work",
                        item.pending.key()
                    );
                    self.lanes.clear();
                    self.lanes.push(None);
                    while let Some((_, pending)) = busy.pop_back() {
                        manifest.push_front(pending);
                    }
                    None
                }
                Ok(Reply::Ready) => return Err("unexpected second child startup".into()),
                Err(_) if cancel() => break,
                Err(e) => {
                    eprintln!(
                        "[preload] child PID {} lost at {} ({e}); skipping this pipeline and restarting for remaining work",
                        self.lanes[idx].as_ref().unwrap().process.id(),
                        item.pending.key()
                    );
                    self.lanes[idx].take();
                    None
                }
            };
            let count = 1 + item.aliases.len();
            if let Some((record, replace)) = result {
                if record.loaded {
                    blobs::LOADED.fetch_add(1, Ordering::Relaxed);
                } else {
                    blobs::queue(record.key, Arc::new(record.data), replace);
                    blobs::MADE.fetch_add(1, Ordering::Relaxed);
                }
                for (key, run_own) in std::iter::once((&item.pending.key, item.run_own))
                    .chain(item.aliases.iter().map(|(k, r)| (k, *r)))
                {
                    if run_own {
                        blobs::forget_warm_map(key);
                    } else {
                        blobs::note_warm_map_key(key, record.key);
                    }
                }
                built.insert(record.key);
                blobs::record_passed_over(item.aliases.len() as u64);
            } else {
                eprintln!(
                    "[preload] failed pipeline {} ({} aliases)",
                    item.pending.key(),
                    item.aliases.len()
                );
                blobs::forget_warm_map(item.pending.key());
                for (alias, _) in &item.aliases {
                    blobs::forget_warm_map(alias);
                }
                failed.fetch_add(count, Ordering::Relaxed);
            }
            done.fetch_add(count, Ordering::Relaxed);
            if progress.elapsed() >= Duration::from_secs(2) {
                println!(
                    "[preload] Intel workers: {} / {total} descriptors | {:.1}/s",
                    total - manifest.len() - busy.len(),
                    (total - manifest.len() - busy.len()) as f64 / began.elapsed().as_secs_f64()
                );
                progress = Instant::now();
            }
        }
        if !cancel() {
            blobs::flush_writers_barrier();
            ensure_durable(built)?;
        }
        Ok(())
    }
}

fn ensure_durable(built: &HashSet<[u8; 16]>) -> Result<(), String> {
    if blobs::queued_writes() != 0 || built.iter().any(|key| !blobs::on_disk_key_now(key)) {
        return Err("Intel preload writer did not persist every acknowledged key".into());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn job() -> Work {
        Work {
            pending: Arc::new(Pending::new_with_key(Vec::new(), None, "pending".into())),
            body: vec![0, 0],
            expected: Some([5; 16]),
        }
    }

    fn simulate(bytes: Vec<u8>) -> (Result<()>, Vec<Response>) {
        let (tx, requests) = mpsc::channel();
        tx.send(job()).unwrap();
        drop(tx);
        let (tx, replies) = mpsc::channel();
        let result = exchange(Vec::new(), Cursor::new(bytes), requests, &tx, "scope");
        drop(tx);
        (result, replies.into_iter().collect())
    }

    #[test]
    fn child_exit_and_wrong_scope_never_acknowledge_a_record() {
        for input in [
            b"@intel-preload ready scope\n".as_slice(),
            b"@intel-preload ready other\n",
            b"@intel-preload ready scope\n@intel-preload lookup\n\x00",
        ] {
            let (result, replies) = simulate(input.to_vec());
            assert!(result.is_err());
            assert!(replies.iter().all(|r| matches!(r, Ok(Reply::Ready))));
        }
    }

    #[test]
    fn child_record_must_match_lookup_key_digest_and_length() {
        let mut valid = b"@intel-preload ready scope\n@intel-preload lookup\n".to_vec();
        valid.extend_from_slice(&[5; 16]);
        valid.extend_from_slice(b"@intel-preload record pending\n");
        let key_at = valid.len();
        valid.extend_from_slice(&[5; 16]);
        valid.push(0);
        put(&mut valid, &blobs::build_record(b"blob")).unwrap();
        let (result, replies) = simulate(valid.clone());
        assert!(result.is_ok());
        assert!(matches!(
            replies.as_slice(),
            [Ok(Reply::Ready), Ok(Reply::Finished(Some(_)))]
        ));
        for at in [key_at, valid.len() - 1] {
            let mut bad = valid.clone();
            bad[at] ^= 1;
            assert!(simulate(bad).0.is_err());
        }
        valid.pop();
        assert!(simulate(valid).0.is_err());
    }

    /// The host refused the pipeline under the name the parent knows, and the child made it with
    /// the program's own translation: a name of its own, and no reason to give the child up.
    #[test]
    fn a_pipeline_made_in_another_way_after_a_refusal_is_taken() {
        let made_as = |names: &[u8]| {
            let mut input = b"@intel-preload ready scope\n".to_vec();
            for &name in names {
                input.extend_from_slice(b"@intel-preload lookup\n");
                input.extend_from_slice(&[name; 16]);
            }
            input.extend_from_slice(b"@intel-preload record pending\n");
            input.extend_from_slice(&[names[names.len() - 1]; 16]);
            input.push(0);
            put(&mut input, &blobs::build_record(b"blob")).unwrap();
            simulate(input)
        };
        // (5 is the name the job expects.)
        let (result, replies) = made_as(&[5, 6]);
        assert!(result.is_ok());
        assert!(
            matches!(replies.as_slice(), [Ok(Reply::Ready), Ok(Reply::Finished(Some((record, _))))] if record.key == [6; 16])
        );
        assert!(
            made_as(&[6]).0.is_err(),
            "its first name is another: it does not name as the parent does"
        );
    }
}
