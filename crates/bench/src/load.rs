//! CPU load kernels and the thread driver that pins them to logical CPUs.
//!
//! Ported from `spin-load.ps1` / the `CatchLoad` class in `core-catch.ps1` (xorshift64 spin, `on_ms` of work per
//! `period_ms`, thread pinned with SetThreadAffinityMask / sched_setaffinity). `Kernel::Check` adds a result check
//! for the "Quick per-core screen": every chunk is verified against an answer computed a different way.
//!
//! Safety: `ThreadLoad` refuses to start more threads than its `max_threads` cap. Unit tests in this crate use a cap
//! of 1 and run the real kernel for under a second.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kernel {
    /// xorshift64 spin, no checking (catch, idle, vmap).
    Spin,
    /// Integer LCG lanes + exact float adds, every chunk verified (screen).
    Check,
    /// AVX2/FMA-style vector loop, no checking (the `heavy` core probe): see [`HeavyState`].
    Heavy,
}

#[derive(Clone, Debug)]
pub struct LoadSpec {
    pub kernel: Kernel,
    /// `Some(list)`: one thread per listed logical CPU, each pinned. `None`: `threads` unpinned threads.
    pub cpus: Option<Vec<usize>>,
    pub threads: usize,
    /// Milliseconds of work per `period_ms`. `on_ms >= period_ms` means continuous.
    pub on_ms: u32,
    pub period_ms: u32,
}

impl LoadSpec {
    pub fn pinned(cpu: usize, on_ms: u32, period_ms: u32, kernel: Kernel) -> Self {
        LoadSpec { kernel, cpus: Some(vec![cpu]), threads: 1, on_ms, period_ms }
    }
    /// One thread per listed logical CPU, each pinned to its own CPU (e.g. both SMT siblings of a core). `cpus` must not be empty.
    pub fn pinned_set(cpus: Vec<usize>, on_ms: u32, period_ms: u32, kernel: Kernel) -> Self {
        let threads = cpus.len();
        LoadSpec { kernel, cpus: Some(cpus), threads, on_ms, period_ms }
    }
    pub fn unpinned(threads: usize, on_ms: u32, period_ms: u32, kernel: Kernel) -> Self {
        LoadSpec { kernel, cpus: None, threads, on_ms, period_ms }
    }
    pub fn thread_count(&self) -> usize {
        match &self.cpus {
            Some(c) => c.len(),
            None => self.threads,
        }
    }
    pub fn continuous(&self) -> bool {
        self.on_ms >= self.period_ms
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadStats {
    pub chunks: u64,
    pub mismatches: u64,
}

pub trait LoadDriver: Send + Sync {
    /// Start `spec`, replacing any load already running. Fails (and runs nothing) if a thread cannot be pinned.
    fn start(&self, spec: &LoadSpec) -> io::Result<()>;
    /// Counters of the current (or last) load.
    fn stats(&self) -> LoadStats;
    /// Stop and join every thread; returns the final counters.
    fn stop(&self) -> LoadStats;
}

// ---------------------------------------------------------------------------------------------------------------------
// Kernels

/// 2000 xorshift iterations, as in the PowerShell tools (the time check happens between chunks).
#[inline(never)]
pub fn spin_chunk(x: &mut u64) {
    let mut v = std::hint::black_box(*x);
    for _ in 0..2000 {
        v ^= v << 13;
        v ^= v >> 7;
        v ^= v << 17;
    }
    *x = std::hint::black_box(v);
}

// ---------------------------------------------------------------------------------------------------------------------
// The heavy kernel (the `heavy` core probe)
//
// A spin of xorshift draws 7-9 W per core on the owner's 9950X with both SMT threads loaded; Cinebench draws more (about 11-12 W) because it
// keeps the vector units busy. The heavy kernel is a mix: four xorshift64 generators run on 256-bit integer lanes (16 bit-twiddling ops per
// iteration), each generator's output is converted to floats, and eight independent f32x8 accumulators take a fused multiply-add of it, so
// the FMA pipes are busy and the data keeps changing every iteration (a loop that converges to a fixed point toggles fewer bits and draws
// less). Eight accumulators are more than the FMA latency x ports needs, so the pipes do not wait on a dependency.
//
// NOT MEASURED: how many watts this draws has not been checked on hardware (nobody runs a probe while this is built). The constants below
// are where to turn it up or down; a heavy probe's own `power_w` per core says what it really drew.
//
// Choosing the code: AVX2 + FMA when the CPU has both (checked at run time with `is_x86_feature_detected!`, once), else a scalar loop with
// the same integer part and the same shape of float part (a multiply and an add where the vector code has one fused op). The scalar
// loop is a fallback so the probe still runs on any CPU: it draws far less, and the probe result says which code ran (`kernel`).

/// Independent xorshift generators (each is 4 x u64 = one 256-bit register).
pub const HEAVY_GENS: usize = 4;
/// Independent f32x8 accumulators.
pub const HEAVY_ACCS: usize = 8;
/// Iterations of the vector loop between two checks of the stop flag. One iteration is 24 integer ops, 4 conversions and 8 fused
/// multiply-adds; this many take well under a millisecond.
pub const HEAVY_ITERS: u32 = 16_384;
/// The accumulator update is `acc = acc * HEAVY_DECAY + float(random int32)`: with |decay| < 1 the values stay bounded (under 6 x 10^9) and
/// never turn into denormals or infinities. The decay has a dense mantissa on purpose: a multiplier like 0.5 is a shift and toggles little.
const HEAVY_DECAY: f32 = 0.618_034;

/// State of one heavy-kernel thread.
#[derive(Clone)]
pub struct HeavyState {
    /// Generators: `gen[g]` holds four u64 lanes.
    gen: [[u64; 4]; HEAVY_GENS],
    /// Accumulators: eight f32 lanes each.
    acc: [[f32; 8]; HEAVY_ACCS],
}

impl HeavyState {
    pub fn new(seed: u64) -> Self {
        let mut gen = [[0u64; 4]; HEAVY_GENS];
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(0xD1B5_4A32_D192_ED03) | 1;
        for g in gen.iter_mut() {
            for lane in g.iter_mut() {
                // splitmix64: any nonzero start is fine for xorshift; the lanes just must differ
                s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = s;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                *lane = (z ^ (z >> 31)) | 1;
            }
        }
        let mut acc = [[0f32; 8]; HEAVY_ACCS];
        for (a, row) in acc.iter_mut().enumerate() {
            for (l, v) in row.iter_mut().enumerate() {
                *v = 1.0 + (a * 8 + l) as f32 * 0.015625;
            }
        }
        HeavyState { gen, acc }
    }

    /// Run `iters` iterations on the best code this CPU has.
    pub fn run(&mut self, iters: u32) {
        self.run_with(iters, heavy_simd_available());
    }

    /// Run `iters` iterations on the AVX2/FMA code (`simd`, only honoured when the CPU has it) or the scalar code.
    pub fn run_with(&mut self, iters: u32, simd: bool) {
        #[cfg(target_arch = "x86_64")]
        {
            if simd && heavy_simd_available() {
                // SAFETY: the CPU reports AVX2 and FMA (checked just above, at run time).
                unsafe { heavy_avx2(self, iters) };
                return;
            }
        }
        let _ = simd;
        heavy_scalar(self, iters);
    }

    /// Sum of the accumulators: a cheap way for tests (and the optimiser) to see that the loop did something.
    pub fn checksum(&self) -> f64 {
        self.acc.iter().flatten().map(|v| *v as f64).sum()
    }
}

/// Does this CPU run the vector kernel (AVX2 and FMA)? Checked once.
pub fn heavy_simd_available() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        use std::sync::OnceLock;
        static HAS: OnceLock<bool> = OnceLock::new();
        *HAS.get_or_init(|| std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma"))
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Which code the heavy kernel runs on this CPU, as `ProbeResult.kernel` says it: `"avx2+fma"` or `"scalar"`.
pub fn heavy_kernel_name() -> &'static str {
    if heavy_simd_available() {
        "avx2+fma"
    } else {
        "scalar"
    }
}

/// The scalar loop: the same integer generators and the same shape of float update, one lane at a time.
#[inline(never)]
fn heavy_scalar(st: &mut HeavyState, iters: u32) {
    let mut gen = std::hint::black_box(st.gen);
    let mut acc = std::hint::black_box(st.acc);
    for _ in 0..iters {
        for g in gen.iter_mut() {
            for x in g.iter_mut() {
                *x ^= *x << 13;
                *x ^= *x >> 7;
                *x ^= *x << 17;
            }
        }
        for (a, row) in acc.iter_mut().enumerate() {
            let g = &gen[a % HEAVY_GENS];
            for (l, v) in row.iter_mut().enumerate() {
                // the vector code converts the register's eight signed 32-bit halves: lane l is half (l & 1) of u64 lane (l >> 1)
                let word = g[l >> 1];
                let half = if l & 1 == 0 { word as u32 } else { (word >> 32) as u32 } as i32;
                *v = *v * HEAVY_DECAY + half as f32;
            }
        }
    }
    st.gen = std::hint::black_box(gen);
    st.acc = std::hint::black_box(acc);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn heavy_avx2(st: &mut HeavyState, iters: u32) {
    use std::arch::x86_64::*;
    // 4 generators + 8 accumulators + the decay constant = 13 of the 16 vector registers
    let mut g0 = _mm256_loadu_si256(st.gen[0].as_ptr() as *const __m256i);
    let mut g1 = _mm256_loadu_si256(st.gen[1].as_ptr() as *const __m256i);
    let mut g2 = _mm256_loadu_si256(st.gen[2].as_ptr() as *const __m256i);
    let mut g3 = _mm256_loadu_si256(st.gen[3].as_ptr() as *const __m256i);
    let mut a0 = _mm256_loadu_ps(st.acc[0].as_ptr());
    let mut a1 = _mm256_loadu_ps(st.acc[1].as_ptr());
    let mut a2 = _mm256_loadu_ps(st.acc[2].as_ptr());
    let mut a3 = _mm256_loadu_ps(st.acc[3].as_ptr());
    let mut a4 = _mm256_loadu_ps(st.acc[4].as_ptr());
    let mut a5 = _mm256_loadu_ps(st.acc[5].as_ptr());
    let mut a6 = _mm256_loadu_ps(st.acc[6].as_ptr());
    let mut a7 = _mm256_loadu_ps(st.acc[7].as_ptr());
    let decay = _mm256_set1_ps(HEAVY_DECAY);

    // xorshift64 on four u64 lanes: x ^= x << 13; x ^= x >> 7; x ^= x << 17
    macro_rules! xorshift {
        ($x:ident) => {
            $x = _mm256_xor_si256($x, _mm256_slli_epi64($x, 13));
            $x = _mm256_xor_si256($x, _mm256_srli_epi64($x, 7));
            $x = _mm256_xor_si256($x, _mm256_slli_epi64($x, 17));
        };
    }
    for _ in 0..iters {
        xorshift!(g0);
        xorshift!(g1);
        xorshift!(g2);
        xorshift!(g3);
        let f0 = _mm256_cvtepi32_ps(g0);
        let f1 = _mm256_cvtepi32_ps(g1);
        let f2 = _mm256_cvtepi32_ps(g2);
        let f3 = _mm256_cvtepi32_ps(g3);
        a0 = _mm256_fmadd_ps(a0, decay, f0);
        a1 = _mm256_fmadd_ps(a1, decay, f1);
        a2 = _mm256_fmadd_ps(a2, decay, f2);
        a3 = _mm256_fmadd_ps(a3, decay, f3);
        a4 = _mm256_fmadd_ps(a4, decay, f0);
        a5 = _mm256_fmadd_ps(a5, decay, f1);
        a6 = _mm256_fmadd_ps(a6, decay, f2);
        a7 = _mm256_fmadd_ps(a7, decay, f3);
    }

    _mm256_storeu_si256(st.gen[0].as_mut_ptr() as *mut __m256i, g0);
    _mm256_storeu_si256(st.gen[1].as_mut_ptr() as *mut __m256i, g1);
    _mm256_storeu_si256(st.gen[2].as_mut_ptr() as *mut __m256i, g2);
    _mm256_storeu_si256(st.gen[3].as_mut_ptr() as *mut __m256i, g3);
    _mm256_storeu_ps(st.acc[0].as_mut_ptr(), a0);
    _mm256_storeu_ps(st.acc[1].as_mut_ptr(), a1);
    _mm256_storeu_ps(st.acc[2].as_mut_ptr(), a2);
    _mm256_storeu_ps(st.acc[3].as_mut_ptr(), a3);
    _mm256_storeu_ps(st.acc[4].as_mut_ptr(), a4);
    _mm256_storeu_ps(st.acc[5].as_mut_ptr(), a5);
    _mm256_storeu_ps(st.acc[6].as_mut_ptr(), a6);
    _mm256_storeu_ps(st.acc[7].as_mut_ptr(), a7);
}

pub const LANES: usize = 8;
const LCG_A: u64 = 6364136223846793005;
const LCG_C: u64 = 1442695040888963407;
const CHECK_ITERS: u32 = 16_384;

/// Eight independent LCG lanes (`x = x*A + c_lane`, wrapping u64) plus eight f64 lanes that add 0.5 each step
/// (exactly representable, so the sum is exact). After a chunk the lanes are compared with the closed form
/// `x_n = A^n x_0 + c (A^n - 1)/(A - 1)` (computed by repeated squaring) and `y_0 + n/2`. A core that computes a
/// wrong product or sum diverges from the closed form and is caught on the same chunk.
#[derive(Clone)]
pub struct CheckState {
    pub x: [u64; LANES],
    pub y: [f64; LANES],
}

#[derive(Clone)]
pub struct CheckSnapshot {
    x: [u64; LANES],
    y: [f64; LANES],
}

fn lane_c(l: usize) -> u64 {
    LCG_C.wrapping_add((l as u64).wrapping_mul(2))
}

/// (p, s) such that applying `x -> A x + c` n times gives `p*x + s*c` (wrapping).
fn affine_pow(n: u64) -> (u64, u64) {
    // map (p, s): x -> p*x + s*c. compose(m1 then m2) = (p1 p2, p2 s1 + s2).
    let compose = |m1: (u64, u64), m2: (u64, u64)| (m1.0.wrapping_mul(m2.0), m2.0.wrapping_mul(m1.1).wrapping_add(m2.1));
    let mut result = (1u64, 0u64); // identity
    let mut base = (LCG_A, 1u64);
    let mut e = n;
    while e > 0 {
        if e & 1 == 1 {
            result = compose(result, base);
        }
        base = compose(base, base);
        e >>= 1;
    }
    result
}

impl CheckState {
    pub fn new(seed: u64) -> Self {
        let mut x = [0u64; LANES];
        for (l, v) in x.iter_mut().enumerate() {
            *v = seed.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(l as u64 + 1);
        }
        let mut y = [0f64; LANES];
        for (l, v) in y.iter_mut().enumerate() {
            *v = l as f64;
        }
        CheckState { x, y }
    }

    pub fn snapshot(&self) -> CheckSnapshot {
        CheckSnapshot { x: self.x, y: self.y }
    }

    /// Run the arithmetic only (no verification).
    #[inline(never)]
    pub fn run_raw(&mut self, iters: u32) {
        let mut x = std::hint::black_box(self.x);
        let mut y = std::hint::black_box(self.y);
        let c: [u64; LANES] = std::array::from_fn(lane_c);
        for _ in 0..iters {
            for l in 0..LANES {
                x[l] = x[l].wrapping_mul(LCG_A).wrapping_add(c[l]);
                y[l] += 0.5;
            }
        }
        self.x = std::hint::black_box(x);
        self.y = std::hint::black_box(y);
    }

    /// Compare the current lanes with the closed-form answer for `iters` steps from `before`.
    pub fn verify(&self, before: &CheckSnapshot, iters: u32) -> bool {
        let (p, s) = affine_pow(iters as u64);
        for l in 0..LANES {
            let want = p.wrapping_mul(before.x[l]).wrapping_add(s.wrapping_mul(lane_c(l)));
            if self.x[l] != want {
                return false;
            }
            let want_y = before.y[l] + 0.5 * iters as f64;
            if self.y[l].to_bits() != want_y.to_bits() {
                return false;
            }
        }
        true
    }

    /// One verified chunk. On a mismatch the state is re-synced to the expected answer so the run can keep counting.
    pub fn chunk(&mut self, iters: u32) -> bool {
        let before = self.snapshot();
        self.run_raw(iters);
        let ok = self.verify(&before, iters);
        if !ok {
            let (p, s) = affine_pow(iters as u64);
            for l in 0..LANES {
                self.x[l] = p.wrapping_mul(before.x[l]).wrapping_add(s.wrapping_mul(lane_c(l)));
                self.y[l] = before.y[l] + 0.5 * iters as f64;
            }
        }
        ok
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Pinning

/// Pin the calling thread to one logical CPU.
#[cfg(windows)]
pub fn pin_current_thread(cpu: usize) -> io::Result<()> {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadAffinityMask};
    if cpu >= 64 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "logical CPU >= 64 (processor groups) not supported"));
    }
    let prev = unsafe { SetThreadAffinityMask(GetCurrentThread(), 1usize << cpu) };
    if prev == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub fn pin_current_thread(cpu: usize) -> io::Result<()> {
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut set);
        // pid 0 = the calling thread
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Other platforms: no pinning, so no per-core tests (the runner refuses them instead of running unpinned).
#[cfg(not(any(windows, target_os = "linux")))]
pub fn pin_current_thread(_cpu: usize) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "thread pinning is not implemented on this platform"))
}

// ---------------------------------------------------------------------------------------------------------------------
// Thread driver

#[derive(Default)]
struct Counters {
    chunks: AtomicU64,
    mismatches: AtomicU64,
}

impl Counters {
    fn load(&self) -> LoadStats {
        LoadStats { chunks: self.chunks.load(Ordering::Relaxed), mismatches: self.mismatches.load(Ordering::Relaxed) }
    }
}

struct Active {
    stop: Arc<AtomicBool>,
    handles: Vec<JoinHandle<()>>,
}

pub struct ThreadLoad {
    max_threads: usize,
    counters: Mutex<Arc<Counters>>,
    active: Mutex<Option<Active>>,
}

impl ThreadLoad {
    /// `max_threads`: hard cap on simultaneous load threads (the runner passes the logical CPU count; test code 1).
    pub fn new(max_threads: usize) -> Self {
        ThreadLoad { max_threads: max_threads.max(1), counters: Mutex::new(Arc::new(Counters::default())), active: Mutex::new(None) }
    }

    fn join_active(&self) {
        if let Some(a) = self.active.lock().unwrap().take() {
            a.stop.store(true, Ordering::SeqCst);
            for h in a.handles {
                let _ = h.join();
            }
        }
    }
}

impl Drop for ThreadLoad {
    fn drop(&mut self) {
        self.join_active();
    }
}

fn worker(spec: LoadSpec, cpu: Option<usize>, idx: usize, stop: Arc<AtomicBool>, counters: Arc<Counters>, ack: mpsc::Sender<io::Result<()>>) {
    if let Some(cpu) = cpu {
        if let Err(e) = pin_current_thread(cpu) {
            let _ = ack.send(Err(e));
            return;
        }
    }
    let _ = ack.send(Ok(()));
    drop(ack);
    let mut spin_x: u64 = 88172645463325252u64.wrapping_add(idx as u64);
    let mut check = CheckState::new(idx as u64 + 1);
    let mut heavy = (spec.kernel == Kernel::Heavy).then(|| HeavyState::new(idx as u64 + 1));
    let simd = heavy_simd_available();
    let mut one_chunk = |counters: &Counters| match spec.kernel {
        Kernel::Spin => {
            spin_chunk(&mut spin_x);
            counters.chunks.fetch_add(1, Ordering::Relaxed);
        }
        Kernel::Heavy => {
            if let Some(h) = heavy.as_mut() {
                h.run_with(HEAVY_ITERS, simd);
            }
            counters.chunks.fetch_add(1, Ordering::Relaxed);
        }
        Kernel::Check => {
            let ok = check.chunk(CHECK_ITERS);
            counters.chunks.fetch_add(1, Ordering::Relaxed);
            if !ok {
                counters.mismatches.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
    let period = Duration::from_millis(spec.period_ms.max(1) as u64);
    let on = Duration::from_millis(spec.on_ms as u64);
    while !stop.load(Ordering::Relaxed) {
        if spec.continuous() {
            while !stop.load(Ordering::Relaxed) {
                one_chunk(&counters);
            }
            break;
        }
        let t0 = Instant::now();
        while t0.elapsed() < on && !stop.load(Ordering::Relaxed) {
            one_chunk(&counters);
        }
        // rest of the period, in short slices so stop is prompt
        while t0.elapsed() < period && !stop.load(Ordering::Relaxed) {
            let left = period.saturating_sub(t0.elapsed());
            std::thread::sleep(left.min(Duration::from_millis(5)));
        }
    }
    std::hint::black_box(spin_x);
    if let Some(h) = heavy {
        std::hint::black_box(h.checksum());
    }
}

impl LoadDriver for ThreadLoad {
    fn start(&self, spec: &LoadSpec) -> io::Result<()> {
        self.join_active();
        let n = spec.thread_count();
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "load with no threads"));
        }
        if n > self.max_threads {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{n} load threads requested, cap is {}", self.max_threads),
            ));
        }
        if spec.on_ms == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "load with on_ms = 0 (use stop for idle)"));
        }
        let counters = Arc::new(Counters::default());
        *self.counters.lock().unwrap() = counters.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let mut handles = Vec::new();
        for i in 0..n {
            let cpu = spec.cpus.as_ref().map(|c| c[i]);
            let (s, st, ct, ack) = (spec.clone(), stop.clone(), counters.clone(), tx.clone());
            let h = std::thread::Builder::new().name(format!("cb-load-{i}")).spawn(move || worker(s, cpu, i, st, ct, ack))?;
            handles.push(h);
        }
        drop(tx);
        let mut failure: Option<io::Error> = None;
        for _ in 0..n {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => failure = Some(e),
                Err(_) => failure = Some(io::Error::new(io::ErrorKind::TimedOut, "load thread did not start")),
            }
        }
        if let Some(e) = failure {
            stop.store(true, Ordering::SeqCst);
            for h in handles {
                let _ = h.join();
            }
            return Err(e);
        }
        *self.active.lock().unwrap() = Some(Active { stop, handles });
        Ok(())
    }

    fn stats(&self) -> LoadStats {
        self.counters.lock().unwrap().load()
    }

    fn stop(&self) -> LoadStats {
        self.join_active();
        self.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_form_matches_the_loop() {
        let mut s = CheckState::new(7);
        for _ in 0..5 {
            assert!(s.chunk(1000));
        }
        // a chunk of length 0 verifies trivially
        assert!(s.chunk(0));
    }

    #[test]
    fn a_wrong_lane_is_caught_and_state_resyncs() {
        let mut s = CheckState::new(3);
        let before = s.snapshot();
        s.run_raw(500);
        assert!(s.verify(&before, 500));
        // a flipped bit in an integer lane
        let mut bad = s.clone();
        bad.x[5] ^= 1 << 41;
        assert!(!bad.verify(&before, 500));
        // a flipped bit in a float lane
        let mut bad = s.clone();
        bad.y[2] = f64::from_bits(bad.y[2].to_bits() ^ 1);
        assert!(!bad.verify(&before, 500));
    }

    #[test]
    fn affine_pow_small_cases() {
        assert_eq!(affine_pow(0), (1, 0));
        assert_eq!(affine_pow(1), (LCG_A, 1));
        let (p2, s2) = affine_pow(2);
        assert_eq!(p2, LCG_A.wrapping_mul(LCG_A));
        assert_eq!(s2, LCG_A.wrapping_add(1));
    }

    #[test]
    fn thread_cap_is_enforced() {
        let l = ThreadLoad::new(1);
        let spec = LoadSpec::unpinned(2, 100, 100, Kernel::Spin);
        let e = l.start(&spec).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(l.stats(), LoadStats::default());
    }

    #[test]
    fn the_heavy_kernel_changes_its_state_and_stays_finite_and_bounded() {
        // a few thousand iterations of the real kernel: microseconds of work on one thread
        for simd in [false, true] {
            let mut h = HeavyState::new(3);
            let before = h.checksum();
            for _ in 0..4 {
                h.run_with(2000, simd);
            }
            let after = h.checksum();
            assert!(after.is_finite() && after != before, "simd={simd}: {before} -> {after}");
            for v in h.acc.iter().flatten() {
                assert!(v.is_finite() && v.abs() < 6.0e9 && (*v == 0.0 || v.is_normal()), "simd={simd}: {v}");
            }
            // the generators never fall into the all-zero state of xorshift
            assert!(h.gen.iter().flatten().all(|x| *x != 0));
        }
    }

    #[test]
    fn the_scalar_fallback_and_the_vector_code_agree() {
        // same integer part, bit for bit; the float part differs only by the fused multiply-add's single rounding
        if !heavy_simd_available() {
            eprintln!("no AVX2/FMA here: the vector code is not compared");
            return;
        }
        let (mut a, mut b) = (HeavyState::new(11), HeavyState::new(11));
        a.run_with(5000, false);
        b.run_with(5000, true);
        assert_eq!(a.gen, b.gen, "the integer generators are exact in both");
        let scale = a.acc.iter().flatten().fold(0f32, |m, v| m.max(v.abs()));
        let worst = a.acc.iter().flatten().zip(b.acc.iter().flatten()).fold(0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(scale > 1.0e6 && worst / scale < 1.0e-5, "worst difference {worst} of scale {scale}");
    }

    #[test]
    fn the_scalar_loop_is_deterministic_and_the_seed_matters() {
        let run = |seed: u64| {
            let mut h = HeavyState::new(seed);
            h.run_with(300, false);
            h.checksum()
        };
        assert_eq!(run(5), run(5));
        assert_ne!(run(5), run(6));
    }

    #[test]
    fn the_kernel_name_follows_the_cpu() {
        assert_eq!(heavy_kernel_name(), if heavy_simd_available() { "avx2+fma" } else { "scalar" });
        // asking for the vector code on a CPU without it falls back instead of crashing: run_with(…, true) is always safe
        let mut h = HeavyState::new(1);
        h.run_with(10, true);
    }

    #[test]
    fn real_kernels_one_thread_under_a_second() {
        // SAFETY RULE for this crate's tests: at most 1 load thread, at most 1 second in total.
        let cpu = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).saturating_sub(1);
        let l = ThreadLoad::new(1);
        l.start(&LoadSpec::pinned(cpu, 100, 100, Kernel::Check)).unwrap();
        std::thread::sleep(Duration::from_millis(350));
        let st = l.stop();
        assert!(st.chunks > 0, "check kernel ran");
        assert_eq!(st.mismatches, 0, "no mismatches on a healthy core");

        l.start(&LoadSpec::pinned(cpu, 25, 100, Kernel::Spin)).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        let st = l.stop();
        assert!(st.chunks > 0, "bursty spin ran");

        // the heavy kernel through the thread driver: one thread, bursty (a quarter of the time), a quarter of a second
        l.start(&LoadSpec::pinned(cpu, 25, 100, Kernel::Heavy)).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        let st = l.stop();
        assert!(st.chunks > 0, "heavy kernel ran");
    }
}
