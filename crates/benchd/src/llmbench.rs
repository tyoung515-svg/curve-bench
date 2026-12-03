//! LLM bench (docs/LLM-BENCH.md). Two ways in, one measurement:
//!
//! - **Built-in**: a pinned small model (Qwen3.5-0.8B Q4_K_M from unsloth/Qwen3.5-0.8B-GGUF, checked by SHA-256, downloaded
//!   only when asked) run by a llama.cpp `llama-server` that benchd starts on 127.0.0.1 and stops afterwards. `cpu` mode
//!   hides every GPU from it (`CUDA_VISIBLE_DEVICES=` + `-ngl 0`, so llama.cpp cannot offload even prompt batches);
//!   `gpu` mode offloads every layer. Same file + same prompts = a score comparable across machines and tune profiles.
//! - **Linked**: any server the user already runs (`--url http://127.0.0.1:PORT`). llama.cpp servers are measured exactly
//!   via `/completion` timings; other OpenAI-compatible servers via `/v1/completions` wall time (marked as an estimate).
//!   See docs/LLM-BENCH.md for linking your own models (written for people and agents).
//!
//! Read-only towards the runtime: nothing here changes a server's settings. The prompts are fixed and built in.
//! Measures per run: prefill tok/s (compute-bound), TTFT, decode tok/s (memory-bound), and average power during decode
//! (GPU from NVML in gpu mode, CPU package from RAPL in cpu mode) -> tok/s per watt. N runs after one warm-up; median
//! and spread (max-min) so a tune change can be judged against the noise.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub struct BuiltinModel {
    pub name: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
}

/// The built-in bench model. Changing it changes every built-in score: bump BENCH_SET when you do.
pub const BUILTIN: BuiltinModel = BuiltinModel {
    name: "Qwen3.5-0.8B Q4_K_M",
    file: "Qwen3.5-0.8B-Q4_K_M.gguf",
    url: "https://huggingface.co/unsloth/Qwen3.5-0.8B-GGUF/resolve/main/Qwen3.5-0.8B-Q4_K_M.gguf",
    size: 532_517_120,
    sha256: "bd258782e35f7f458f8aced1adc053e6e92e89bc735ba3be89d38a06121dc517",
};
/// Version of the fixed prompt set + model; results with different sets are not comparable.
pub const BENCH_SET: &str = "basic-1";

/// The built-in MoE model for the `split` mode (expert weights in system RAM, the rest on the GPU): Qwen3.6-35B-A3B
/// (35B total, ~3B active per token) UD-IQ3_XXS, 13.2 GB. Optional; pinned like BUILTIN.
pub const BUILTIN_MOE: BuiltinModel = BuiltinModel {
    name: "Qwen3.6-35B-A3B UD-IQ3_XXS (MoE)",
    file: "Qwen3.6-35B-A3B-UD-IQ3_XXS.gguf",
    url: "https://huggingface.co/unsloth/Qwen3.6-35B-A3B-GGUF/resolve/main/Qwen3.6-35B-A3B-UD-IQ3_XXS.gguf",
    size: 13_211_155_424,
    sha256: "9c964e657212fea1f24905dd7b0a89b82fd807d19fab0b41da14251b07b88fbe",
};

/// An existing file with the model's name and exact size in the usual places (hash checked by the caller).
fn find_local_copy(m: &BuiltinModel) -> Option<PathBuf> {
    let home = user_home();
    let mut dirs = vec![home.join("AI/models"), home.join("models")];
    if let Ok(rd) = std::fs::read_dir(home.join(".cache/huggingface/hub")) {
        for e in rd.flatten() {
            if let Ok(snaps) = std::fs::read_dir(e.path().join("snapshots")) {
                dirs.extend(snaps.flatten().map(|s| s.path()));
            }
        }
    }
    for d in dirs {
        let mut cands = vec![d.join(m.file)];
        if let Ok(rd) = std::fs::read_dir(&d) {
            cands.extend(rd.flatten().map(|e| e.path().join(m.file)));
        }
        if let Some(p) = cands.into_iter().find(|p| std::fs::metadata(p).map(|md| md.len() == m.size).unwrap_or(false)) {
            return Some(std::fs::canonicalize(&p).unwrap_or(p));
        }
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Cpu,
    Gpu,
    /// MoE split: every layer on the GPU except the expert weights, which stay in system RAM (llama.cpp --cpu-moe).
    Split,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Cpu => "cpu",
            Mode::Gpu => "gpu",
            Mode::Split => "split",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Params {
    pub runs: usize,
    pub prefill_tokens: usize,
    pub decode_tokens: usize,
}

impl Default for Params {
    fn default() -> Self {
        Params { runs: 5, prefill_tokens: 2048, decode_tokens: 512 }
    }
}

// ====================================================================================================
// Model file
// ====================================================================================================

/// Where models live when no `--models-dir` is given: next to benchd's data as root, else the user's data folder.
/// When benchd runs as root (the service), the LLM bench works for the desktop user: their home holds the models and the
/// llama.cpp builds, llama-server runs as them, and files the bench creates belong to them. `None` when not root or when
/// no desktop user is found (then root's own paths are used).
#[cfg(target_os = "linux")]
fn desktop_account() -> Option<cb_bench::usersession::Account> {
    use cb_bench::usersession as us;
    if !us::running_as_root() {
        return None;
    }
    let t = us::discover().ok()?;
    us::lookup_account(t.uid).ok().filter(|a| a.uid != 0)
}
#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn desktop_account() -> Option<()> {
    None
}

/// The home the bench works in: the desktop user's when benchd is root, else this process's.
fn user_home() -> PathBuf {
    #[cfg(target_os = "linux")]
    if let Some(a) = desktop_account() {
        return PathBuf::from(a.home);
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

/// Hand a file or folder the bench created (as root) to the desktop user. No-op when not root.
fn give_to_user(p: &Path) {
    #[cfg(target_os = "linux")]
    if let Some(a) = desktop_account() {
        let _ = std::os::unix::fs::chown(p, Some(a.uid), Some(a.gid));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = p;
}

pub fn default_models_dir() -> PathBuf {
    if cfg!(windows) {
        return crate::paths::DataDir::default_for_os().root.join("models");
    }
    #[cfg(target_os = "linux")]
    if desktop_account().is_some() {
        return user_home().join(".local/share/curve-bench/models");
    }
    if std::env::var("USER").map(|u| u == "root").unwrap_or(false) {
        return crate::paths::DataDir::default_for_os().root.join("models");
    }
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| user_home().join(".local/share"));
    base.join("curve-bench/models")
}

fn sha256_file(p: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// The built-in model file, verified. Downloads it (curl, resumable) only when `download` is true.
/// A verified file gets a `.sha256-ok` marker so later runs skip the hash.
pub fn ensure_builtin_model(dir: &Path, download: bool, log: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    ensure_model(&BUILTIN, dir, download, log)
}

/// A pinned model file in `dir`, verified by SHA-256. If missing, an identical copy already on this PC (same name and
/// size under ~/AI/models, ~/models or the Hugging Face cache, hash checked) is linked in as a btrfs/XFS reflink copy, so it
/// takes no extra space; otherwise it is downloaded only when `download` is true.
pub fn ensure_model(m: &BuiltinModel, dir: &Path, download: bool, log: &mut dyn FnMut(&str)) -> Result<PathBuf, String> {
    let path = dir.join(m.file);
    let marker = dir.join(format!("{}.sha256-ok", m.file));
    let size_ok = |p: &Path| std::fs::metadata(p).map(|md| md.len() == m.size).unwrap_or(false);
    if size_ok(&path) && std::fs::read_to_string(&marker).map(|s| s.trim() == m.sha256).unwrap_or(false) {
        return Ok(path);
    }
    if size_ok(&path) {
        log("checking the model file (SHA-256)...");
        if sha256_file(&path).map_err(|e| e.to_string())? == m.sha256 {
            let _ = std::fs::write(&marker, m.sha256);
            give_to_user(&marker);
            return Ok(path);
        }
        return Err(format!("{} exists but its SHA-256 does not match {}; delete it and download again", path.display(), m.name));
    }
    if let Some(src) = find_local_copy(m) {
        log(&format!("found {} at {}; checking it (SHA-256)...", m.name, src.display()));
        if sha256_file(&src).map_err(|e| e.to_string())? == m.sha256 {
            std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            give_to_user(dir);
            let st = Command::new("cp").args(["--reflink=auto"]).arg(&src).arg(&path).status().map_err(|e| e.to_string())?;
            if st.success() {
                let _ = std::fs::write(&marker, m.sha256);
                give_to_user(&marker);
                give_to_user(&path);
                log("linked it in (reflink copy, no extra space on btrfs)");
                return Ok(path);
            }
        }
    }
    if !download {
        return Err(format!(
            "the built-in bench model ({}, {} MB) is not downloaded yet; run with --download (it goes to {})",
            m.name,
            m.size / 1_000_000,
            dir.display()
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            give_to_user(dir);
    let part = dir.join(format!("{}.part", m.file));
    log(&format!("downloading {} ({} MB) from Hugging Face...", m.name, m.size / 1_000_000));
    let st = Command::new("curl")
        .args(["-L", "--fail", "--silent", "--show-error", "-C", "-", "-o"])
        .arg(&part)
        .arg(m.url)
        .status()
        .map_err(|e| format!("curl is needed to download the model: {e}"))?;
    if !st.success() {
        return Err(format!("download failed (curl exit {st})"));
    }
    log("checking the download (SHA-256)...");
    let got = sha256_file(&part).map_err(|e| e.to_string())?;
    if got != m.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(format!("downloaded file has SHA-256 {got}, expected {}; removed it", m.sha256));
    }
    std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
    give_to_user(&path);
    let _ = std::fs::write(&marker, m.sha256);
    Ok(path)
}

// ====================================================================================================
// llama-server (built-in mode)
// ====================================================================================================

/// Devices a llama-server build can use, from `--list-devices` ("CUDA0: NVIDIA ..." lines).
pub fn parse_list_devices(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| l.contains(':') && !l.starts_with("Available devices") && !l.contains("(none)"))
        .filter(|l| l.split(':').next().is_some_and(|k| k.chars().any(|c| c.is_ascii_digit()) && !k.contains(' ')))
        .map(str::to_string)
        .collect()
}

fn list_devices(bin: &Path) -> Vec<String> {
    Command::new(bin)
        .arg("--list-devices")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .output()
        .map(|o| parse_list_devices(&(String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr))))
        .unwrap_or_default()
}

/// Pick a llama-server: `explicit`, else $CB_LLAMA_SERVER, else known locations and PATH. GPU mode needs a build that
/// lists a GPU device; CPU mode takes the first that runs.
pub fn find_llama_server(explicit: Option<&Path>, mode: Mode) -> Result<(PathBuf, Vec<String>), String> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit {
        cands.push(p.to_path_buf());
    } else {
        if let Some(p) = std::env::var_os("CB_LLAMA_SERVER") {
            cands.push(PathBuf::from(p));
        }
        let home = user_home();
        for rel in [".unsloth/llama.cpp/build/bin/llama-server", ".local/bin/llama-server", "llama.cpp/build/bin/llama-server"] {
            cands.push(home.join(rel));
        }
        if let Ok(rd) = std::fs::read_dir(home.join("AI")) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("llama.cpp") {
                    cands.push(e.path().join("build/bin/llama-server"));
                }
            }
        }
        // Windows: the folder Curve Bench installs it to, and next to benchd
        if cfg!(windows) {
            if let Some(pd) = std::env::var_os("ProgramData") {
                cands.push(PathBuf::from(pd).join("CurveBench").join("llama").join("llama-server.exe"));
            }
            if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
                cands.push(d.join("llama").join("llama-server.exe"));
            }
        }
        let exe = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };
        for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
            cands.push(dir.join(exe));
        }
    }
    let mut tried = Vec::new();
    for c in cands.into_iter().filter(|c| c.is_file()) {
        let devs = list_devices(&c);
        if mode == Mode::Cpu || !devs.is_empty() { // gpu and split both need a GPU build
            return Ok((c, devs));
        }
        tried.push(c.display().to_string());
    }
    Err(match mode {
        Mode::Gpu if !tried.is_empty() => format!("no llama-server with GPU support found (CPU-only builds: {}); set CB_LLAMA_SERVER", tried.join(", ")),
        _ => "no llama-server found; install llama.cpp or set CB_LLAMA_SERVER=/path/to/llama-server".into(),
    })
}

/// Physical cores: SMT siblings counted once (Linux sysfs topology, Windows GetLogicalProcessorInformation). A CPU without
/// SMT (the Claw's Lunar Lake) must not be halved.
pub fn physical_cores() -> usize {
    #[cfg(target_os = "linux")]
    {
        let mut firsts = std::collections::BTreeSet::new();
        for e in std::fs::read_dir("/sys/devices/system/cpu").into_iter().flatten().flatten() {
            if let Some(l) = std::fs::read_to_string(e.path().join("topology/thread_siblings_list")).ok() {
                firsts.insert(l.trim().split([',', '-']).next().unwrap_or("").to_string());
            }
        }
        if !firsts.is_empty() {
            return firsts.len();
        }
    }
    #[cfg(windows)]
    {
        let n = crate::win_bridge::core_groups().len();
        if n > 0 {
            return n;
        }
    }
    std::thread::available_parallelism().map(|n| (n.get() / 2).max(1)).unwrap_or(4)
}

pub struct ManagedServer {
    child: Child,
    pub url: String,
    pub log: PathBuf,
}

impl ManagedServer {
    pub fn start(bin: &Path, model: &Path, mode: Mode, ctx: usize, log_dir: &Path) -> Result<Self, String> {
        let port = std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map_err(|e| e.to_string())?.port();
        std::fs::create_dir_all(log_dir).ok();
        give_to_user(log_dir);
        let log = log_dir.join(format!("llama-server-{}.log", mode.as_str()));
        let logf = std::fs::File::create(&log).map_err(|e| e.to_string())?;
        give_to_user(&log);
        let threads = physical_cores(); // llama.cpp scales with physical cores, not SMT threads
        let mut cmd = Command::new(bin);
        // As the service (root): run llama-server as the desktop user, never as root.
        #[cfg(target_os = "linux")]
        if let Some(a) = desktop_account() {
            cb_bench::usersession::run_as(&mut cmd, &a);
        }
        cmd.args(["--host", "127.0.0.1", "--port", &port.to_string(), "-c", &ctx.to_string(), "-np", "1", "-t", &threads.to_string()])
            .arg("-m")
            .arg(model)
            .stdin(Stdio::null())
            .stdout(logf.try_clone().map_err(|e| e.to_string())?)
            .stderr(logf);
        match mode {
            // Hide every GPU so a CUDA build cannot offload prompt batches either: a true CPU number.
            Mode::Cpu => {
                cmd.args(["-ngl", "0"]).env("CUDA_VISIBLE_DEVICES", "").env("HIP_VISIBLE_DEVICES", "").env("GGML_VK_VISIBLE_DEVICES", "");
            }
            Mode::Gpu => {
                cmd.args(["-ngl", "999"]);
            }
            Mode::Split => {
                cmd.args(["-ngl", "999", "--cpu-moe"]);
            }
        }
        let child = cmd.spawn().map_err(|e| format!("cannot start {}: {e}", bin.display()))?;
        let mut s = ManagedServer { child, url: format!("http://127.0.0.1:{port}"), log };
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(120) {
            if let Ok(Some(st)) = s.child.try_wait() {
                return Err(format!("llama-server exited during start ({st}); see {}", s.log.display()));
            }
            if http_get(&s.url, "/health").map(|(c, _)| c == 200).unwrap_or(false) {
                return Ok(s);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = s.child.kill();
        Err(format!("llama-server did not become ready in 120 s; see {}", s.log.display()))
    }
}

impl Drop for ManagedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ====================================================================================================
// Minimal HTTP/1.1 (http:// only; the bench talks to local servers)
// ====================================================================================================

fn split_url(url: &str) -> Result<(String, String), String> {
    let rest = url.strip_prefix("http://").ok_or("only http:// URLs are supported (local servers); put a TLS endpoint behind a local proxy")?;
    let (hostport, base) = rest.split_once('/').map(|(h, p)| (h.to_string(), format!("/{p}"))).unwrap_or((rest.to_string(), String::new()));
    let hostport = if hostport.contains(':') { hostport } else { format!("{hostport}:80") };
    Ok((hostport, base.trim_end_matches('/').to_string()))
}

fn http(url: &str, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Result<(u16, String), String> {
    let (hostport, base) = split_url(url)?;
    let mut s = TcpStream::connect(&hostport).map_err(|e| format!("{hostport}: {e}"))?;
    s.set_read_timeout(Some(timeout)).ok();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let auth = std::env::var("CB_LLM_API_KEY").map(|k| format!("Authorization: Bearer {k}\r\n")).unwrap_or_default();
    write!(
        s,
        "{method} {base}{path} HTTP/1.1\r\nHost: {hostport}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{auth}Connection: close\r\n\r\n{body}",
        body.len()
    )
    .map_err(|e| e.to_string())?;
    let mut r = BufReader::new(s);
    let mut status = String::new();
    r.read_line(&mut status).map_err(|e| e.to_string())?;
    let code: u16 = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or("bad HTTP status line")?;
    let mut chunked = false;
    loop {
        let mut h = String::new();
        r.read_line(&mut h).map_err(|e| e.to_string())?;
        if h.trim().is_empty() {
            break;
        }
        if h.to_ascii_lowercase().starts_with("transfer-encoding:") && h.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        }
    }
    let mut raw = Vec::new();
    r.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let text = if chunked { dechunk(&raw) } else { String::from_utf8_lossy(&raw).to_string() };
    Ok((code, text))
}

fn dechunk(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let Some(nl) = raw[i..].windows(2).position(|w| w == b"\r\n") else { break };
        let size = usize::from_str_radix(String::from_utf8_lossy(&raw[i..i + nl]).trim().split(';').next().unwrap_or("0"), 16).unwrap_or(0);
        i += nl + 2;
        if size == 0 || i + size > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[i..i + size]);
        i += size + 2;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn http_get(url: &str, path: &str) -> Result<(u16, String), String> {
    http(url, "GET", path, None, Duration::from_secs(5))
}

// ====================================================================================================
// Power sampling during a request
// ====================================================================================================

struct PowerSampler {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<Option<f64>>,
}

/// Average watts over the sampler's life, from energy counters: the NVML board energy for `Gpu`, the RAPL package
/// energy for `Cpu`. Returns once the starting count is read, so the request that follows is fully inside the window.
/// `None` when the source is not readable (no NVIDIA driver, or RAPL is root-only on this kernel).
/// A cumulative energy reading in joules; wraps of the underlying counter are handled inside.
type Energy = Box<dyn FnMut() -> Option<f64> + Send>;

/// 32-bit wrapping energy counter -> cumulative joules.
#[allow(dead_code)]
fn wrapping_energy(mut read: impl FnMut() -> Option<u32> + Send + 'static, unit_j: f64) -> Energy {
    let mut last: Option<u32> = None;
    let mut acc = 0.0f64;
    Box::new(move || {
        let v = read()?;
        if let Some(l) = last {
            acc += v.wrapping_sub(l) as f64 * unit_j;
        }
        last = Some(v);
        Some(acc)
    })
}

/// Windows: the CPU package energy counter through PawnIO (IntelMSR on Intel, AMDFamily17 on AMD). On an SoC with an
/// integrated GPU (the Claw's Arc 140V) this package includes the GPU.
#[cfg(windows)]
fn win_package_energy() -> Option<Energy> {
    use crate::win_pawnio::{modules_dir, PawnSmu};
    if crate::intel_core::is_intel() {
        let m = PawnSmu::open_module(&modules_dir(), "IntelMSR.bin").ok()?;
        let unit = crate::intel_core::rapl_energy_unit(m.msr_read_intel(crate::intel_core::MSR_RAPL_POWER_UNIT)?);
        Some(wrapping_energy(move || m.msr_read_intel(crate::intel_core::MSR_PKG_ENERGY_STATUS).map(|v| v as u32), unit))
    } else {
        let m = PawnSmu::open_module(&modules_dir(), "AMDFamily17.bin").ok()?;
        let unit = smu_core_unit(m.msr_read(crate::smu_core::MSR_PWR_UNIT)?);
        Some(wrapping_energy(move || m.msr_read(crate::smu_core::MSR_PKG_ENERGY_STAT).map(|v| v as u32), unit))
    }
}
#[cfg(windows)]
fn smu_core_unit(v: u64) -> f64 {
    crate::smu_core::energy_unit_j(v)
}

/// NVIDIA board energy (NVML, mJ counter), device 0.
#[cfg(any(target_os = "linux", windows))]
fn nvml_energy() -> Option<Energy> {
    let nvml = nvml_wrapper::Nvml::init().ok()?;
    nvml.device_by_index(0).ok()?.total_energy_consumption().ok()?;
    Some(Box::new(move || nvml.device_by_index(0).ok()?.total_energy_consumption().ok().map(|mj| mj as f64 / 1000.0)))
}

/// Which energy counter a mode is measured with, and its name for the result ("gpu_board", "cpu_package", "soc_package").
fn energy_source(mode: Mode) -> Option<(Energy, &'static str)> {
    match mode {
        Mode::Split => None, // start_powers() adds a Gpu and a Cpu sampler
        Mode::Gpu => {
            #[cfg(any(target_os = "linux", windows))]
            if let Some(e) = nvml_energy() {
                return Some((e, "gpu_board"));
            }
            // no NVIDIA card: an integrated GPU shares the package, so the package counter is the honest number
            #[cfg(windows)]
            if let Some(e) = win_package_energy() {
                return Some((e, "soc_package"));
            }
            None
        }
        Mode::Cpu => {
            #[cfg(target_os = "linux")]
            {
                let read = || -> Option<f64> { Some(std::fs::read_to_string("/sys/class/powercap/intel-rapl:0/energy_uj").ok()?.trim().parse::<u64>().ok()? as f64 / 1e6) };
                read()?;
                Some((Box::new(read), "cpu_package"))
            }
            #[cfg(windows)]
            {
                win_package_energy().map(|e| (e, "cpu_package"))
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            None
        }
    }
}

/// The power source name a mode will report, without starting a sampler.
pub fn power_source_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Split => "gpu_board+cpu_package",
        m => energy_source(m).map_or("none", |(_, n)| n),
    }
}

fn start_power(mode: Mode) -> PowerSampler {
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    // Energy counters over exactly the request: power readings are rolling averages that lag a sub-second decode
    // (NVML read 60 W at a 168 W steady state in the first runs).
    let handle = std::thread::spawn(move || {
        let src = energy_source(mode);
        let Some((mut e, _)) = src else {
            let _ = ready_tx.send(());
            return None;
        };
        let e0 = e();
        let t0 = Instant::now();
        let _ = ready_tx.send(());
        let e0 = e0?;
        while !st.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let e1 = e()?;
        let secs = t0.elapsed().as_secs_f64();
        (e1 >= e0 && secs > 0.0).then(|| (e1 - e0) / secs)
    });
    let _ = ready_rx.recv_timeout(Duration::from_secs(3));
    PowerSampler { stop, handle }
}

/// The samplers a mode needs: split mode draws on both the GPU board and the CPU package.
fn start_powers(mode: Mode) -> Vec<PowerSampler> {
    match mode {
        Mode::Split => vec![start_power(Mode::Gpu), start_power(Mode::Cpu)],
        m => vec![start_power(m)],
    }
}

/// Sum of the samplers' average watts; `None` if any side could not be read (a half-measured total would mislead).
fn finish_all(v: Vec<PowerSampler>) -> Option<f64> {
    let w: Vec<Option<f64>> = v.into_iter().map(PowerSampler::finish).collect();
    w.iter().all(Option::is_some).then(|| w.iter().flatten().sum())
}

impl PowerSampler {
    fn finish(self) -> Option<f64> {
        self.stop.store(true, Ordering::Relaxed);
        self.handle.join().ok().flatten()
    }
}

// ====================================================================================================
// The measurement
// ====================================================================================================

/// The fixed prefill text: a neutral paragraph repeated to roughly `tokens` tokens (~4 chars per token).
pub fn prefill_prompt(tokens: usize) -> String {
    const PARA: &str = "The survey crew measured the river at dawn, noting the depth, the speed of the current and the \
        temperature of the water at each marker. They wrote every number in the logbook, compared it with the readings \
        from the week before, and marked any change larger than the usual daily drift. ";
    let mut s = String::from("Read the following field notes, then answer the question at the end.\n\n");
    while s.len() < tokens * 4 {
        s.push_str(PARA);
    }
    s.push_str("\n\nQuestion: what did the crew measure?\nAnswer:");
    s
}

const DECODE_PROMPT: &str = "Write a long, detailed story about a lighthouse keeper who repairs an old clock.";

#[derive(Debug, Clone, Default)]
pub struct Sample {
    pub prefill_tps: Option<f64>,
    pub ttft_ms: Option<f64>,
    pub prompt_tokens: Option<f64>,
    pub decode_tps: Option<f64>,
    pub decode_tokens: Option<f64>,
    pub power_w: Option<f64>,
    /// Energy per prompt token processed (input), per prompt token served from llama.cpp's prompt cache (cached input),
    /// measured over windows of at least ~1 s because one prefill is far shorter than the energy counters' resolution.
    pub prefill_j_per_token: Option<f64>,
    pub cached_j_per_token: Option<f64>,
    pub cached_tokens: Option<f64>,
}

/// What the endpoint is: llama.cpp (exact `/completion` timings) or another OpenAI-compatible server (wall-clock estimate).
pub fn detect_kind(url: &str) -> &'static str {
    match http_get(url, "/props") {
        Ok((200, b)) if serde_json::from_str::<Value>(&b).map(|v| v.get("default_generation_settings").is_some() || v.get("model_path").is_some()).unwrap_or(false) => "llama.cpp",
        _ => "openai",
    }
}

fn llama_completion(url: &str, prompt: &str, n_predict: usize) -> Result<Value, String> {
    llama_completion_c(url, prompt, n_predict, false)
}

fn llama_completion_c(url: &str, prompt: &str, n_predict: usize, cache: bool) -> Result<Value, String> {
    let body = json!({ "prompt": prompt, "n_predict": n_predict, "temperature": 0.0, "seed": 42, "ignore_eos": true, "cache_prompt": cache });
    let (code, text) = http(url, "POST", "/completion", Some(&body), Duration::from_secs(600))?;
    if code != 200 {
        return Err(format!("/completion answered HTTP {code}: {}", text.chars().take(200).collect::<String>()));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("/completion answer is not JSON: {e}"))?;
    v.get("timings").cloned().ok_or_else(|| "/completion answer has no timings".into())
}

fn openai_completion(url: &str, model: Option<&str>, prompt: &str, max_tokens: usize) -> Result<(f64, f64), String> {
    let mut body = json!({ "prompt": prompt, "max_tokens": max_tokens, "temperature": 0.0, "seed": 42 });
    if let Some(m) = model {
        body["model"] = json!(m);
    }
    let t0 = Instant::now();
    let (code, text) = http(url, "POST", "/v1/completions", Some(&body), Duration::from_secs(600))?;
    let secs = t0.elapsed().as_secs_f64();
    if code != 200 {
        return Err(format!("/v1/completions answered HTTP {code}: {}", text.chars().take(200).collect::<String>()));
    }
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let toks = v.pointer("/usage/completion_tokens").and_then(Value::as_f64).ok_or("no usage.completion_tokens in the answer")?;
    Ok((toks, secs))
}

/// One measured round: a prefill request (1 token out) and a decode request (fixed tokens out, EOS ignored).
pub fn run_once(url: &str, kind: &str, model: Option<&str>, p: &Params, power: Option<Mode>) -> Result<Sample, String> {
    let prompt = prefill_prompt(p.prefill_tokens);
    let mut s = Sample::default();
    if kind == "llama.cpp" {
        let f = |t: &Value, k: &str| t.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        // Input: the uncached prompt, repeated inside one energy window of at least WINDOW.
        const WINDOW: Duration = Duration::from_millis(1000);
        let (mut toks, mut ms, mut n) = (0.0, 0.0, 0.0);
        let pw = power.map(start_powers);
        let t0 = Instant::now();
        while n < 1.0 || (t0.elapsed() < WINDOW && n < 50.0) {
            let t = llama_completion(url, &prompt, 1)?;
            toks += f(&t, "prompt_n");
            ms += f(&t, "prompt_ms");
            n += 1.0;
        }
        let secs = t0.elapsed().as_secs_f64();
        let w = pw.and_then(finish_all);
        if ms > 0.0 {
            s.prefill_tps = Some(toks / (ms / 1000.0));
            s.ttft_ms = Some(ms / n);
            s.prompt_tokens = Some(toks / n);
        }
        s.prefill_j_per_token = w.filter(|_| toks > 0.0).map(|w| w * secs / toks);
        // Cached input: prime the prompt cache, then the same prompt again; llama.cpp reuses the cached KV and only
        // evaluates the few tokens that differ (timings.cache_n = tokens served from the cache).
        llama_completion_c(url, &prompt, 1, true)?;
        let (mut cached, mut n) = (0.0, 0.0);
        let pw = power.map(start_powers);
        let t0 = Instant::now();
        while n < 1.0 || (t0.elapsed() < WINDOW && n < 200.0) {
            let t = llama_completion_c(url, &prompt, 1, true)?;
            cached += f(&t, "cache_n");
            n += 1.0;
        }
        let secs = t0.elapsed().as_secs_f64();
        let w = pw.and_then(finish_all);
        if cached > 0.0 {
            s.cached_tokens = Some(cached / n);
            s.cached_j_per_token = w.map(|w| w * secs / cached);
        }
        // Output: decode.
        let pw = power.map(start_powers);
        let t = llama_completion(url, DECODE_PROMPT, p.decode_tokens)?;
        s.power_w = pw.and_then(finish_all);
        s.decode_tps = t.get("predicted_per_second").and_then(Value::as_f64);
        s.decode_tokens = t.get("predicted_n").and_then(Value::as_f64);
    } else {
        // Wall-clock only: decode tok/s includes the (short) prompt time, so it reads a little low. Marked as an estimate.
        let pw = power.map(start_powers);
        let (toks, secs) = openai_completion(url, model, DECODE_PROMPT, p.decode_tokens)?;
        s.power_w = pw.and_then(finish_all);
        s.decode_tps = Some(toks / secs);
        s.decode_tokens = Some(toks);
    }
    Ok(s)
}

#[derive(Debug, Clone, Copy)]
pub struct Stat {
    pub median: f64,
    pub min: f64,
    pub max: f64,
}

pub fn stat(v: &[f64]) -> Option<Stat> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let m = if s.len() % 2 == 1 { s[s.len() / 2] } else { (s[s.len() / 2 - 1] + s[s.len() / 2]) / 2.0 };
    Some(Stat { median: m, min: s[0], max: s[s.len() - 1] })
}

fn stat_json(v: &[f64]) -> Value {
    stat_json_sig(v, false)
}

/// Energy per token is tiny (GPU input ~0.0015 kWh per 1M tokens): keep 4 significant digits instead of 2 decimals.
fn stat_json_e(v: &[f64]) -> Value {
    stat_json_sig(v, true)
}

fn stat_json_sig(v: &[f64], sig: bool) -> Value {
    let r = |x: f64| if sig { round_sig(x, 4) } else { round2(x) };
    match stat(v) {
        Some(s) => json!({ "median": r(s.median), "min": r(s.min), "max": r(s.max), "spread_pct": round2(if s.median > 0.0 { (s.max - s.min) / s.median * 100.0 } else { 0.0 }) }),
        None => Value::Null,
    }
}

fn round_sig(x: f64, digits: i32) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let p = 10f64.powi(digits - 1 - x.abs().log10().floor() as i32);
    (x * p).round() / p
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Warm up once, then `p.runs` measured rounds; the summary JSON (what the CLI prints and the ledger will store).
pub fn bench(url: &str, kind: &str, model: Option<&str>, p: &Params, power: Option<Mode>, progress: &mut dyn FnMut(&str)) -> Result<Value, String> {
    progress("warm-up...");
    run_once(url, kind, model, &Params { runs: 1, prefill_tokens: 256, decode_tokens: 32 }, None)?;
    let mut samples = Vec::new();
    for i in 0..p.runs {
        let s = run_once(url, kind, model, p, power)?;
        progress(&format!(
            "run {}/{}: prefill {} tok/s, decode {} tok/s{}",
            i + 1,
            p.runs,
            s.prefill_tps.map_or("-".into(), |v| format!("{v:.0}")),
            s.decode_tps.map_or("-".into(), |v| format!("{v:.1}")),
            s.power_w.map_or(String::new(), |w| format!(", {w:.0} W"))
        ));
        samples.push(s);
    }
    let col = |f: fn(&Sample) -> Option<f64>| samples.iter().filter_map(f).collect::<Vec<_>>();
    let per_w: Vec<f64> = samples.iter().filter_map(|s| Some(s.decode_tps? / s.power_w.filter(|w| *w > 0.5)?)).collect();
    // Energy per generated token: watts / tok/s = joules per token. kWh per token is ~1e-7, so also per million tokens
    // (J/token x 1e6 / 3.6e6 J per kWh). Board energy in gpu mode, CPU package in cpu mode: not the whole PC at the wall.
    let j_per_tok: Vec<f64> = samples.iter().filter_map(|s| Some(s.power_w.filter(|w| *w > 0.5)? / s.decode_tps.filter(|t| *t > 0.0)?)).collect();
    let kwh_per_mtok: Vec<f64> = j_per_tok.iter().map(|j| j / 3.6).collect();
    let in_kwh: Vec<f64> = col(|s| s.prefill_j_per_token).iter().map(|j| j / 3.6).collect();
    let cached_kwh: Vec<f64> = col(|s| s.cached_j_per_token).iter().map(|j| j / 3.6).collect();
    Ok(json!({
        "bench_set": BENCH_SET,
        "endpoint_kind": kind,
        "estimate": kind != "llama.cpp",
        "runs": p.runs,
        "prompt_tokens": col(|s| s.prompt_tokens).first(),
        "decode_tokens": p.decode_tokens,
        "prefill_tps": stat_json(&col(|s| s.prefill_tps)),
        "ttft_ms": stat_json(&col(|s| s.ttft_ms)),
        "decode_tps": stat_json(&col(|s| s.decode_tps)),
        "decode_power_w": stat_json(&col(|s| s.power_w)),
        "decode_tps_per_w": stat_json(&per_w),
        "power_source": power.map(power_source_name),
        "decode_j_per_token": stat_json_e(&j_per_tok),
        "decode_kwh_per_mtok": stat_json_e(&kwh_per_mtok),
        // Provider-style pricing inputs: energy per million input / cached-input / output tokens. x your $/kWh = $ per 1M.
        "energy_kwh_per_mtok": {
            "input": stat_json_e(&in_kwh),
            "cached_input": stat_json_e(&cached_kwh),
            "output": stat_json_e(&kwh_per_mtok),
        },
        "cached_tokens": col(|s| s.cached_tokens).first(),
    }))
}

/// Model facts from a llama.cpp server's /props (name, context), when it has them.
pub fn server_props(url: &str) -> Value {
    match http_get(url, "/props") {
        Ok((200, b)) => {
            let v: Value = serde_json::from_str(&b).unwrap_or(Value::Null);
            json!({
                "model_path": v.get("model_path"),
                "n_ctx": v.pointer("/default_generation_settings/n_ctx"),
                "build": v.get("build_info"),
            })
        }
        _ => Value::Null,
    }
}

/// Bytes of weights a model reads per decoded token ~ its GGUF size (all shards of a split model).
pub fn model_bytes(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_string_lossy().to_string();
    if let Some(i) = name.find("-00001-of-") {
        let (stem, rest) = (&name[..i], &name[i + "-00001-of-".len()..]);
        let total: u32 = rest.get(..5)?.parse().ok()?;
        return (1..=total).map(|k| std::fs::metadata(path.with_file_name(format!("{stem}-{k:05}-of-{rest}"))).ok().map(|m| m.len())).sum();
    }
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// Peak DRAM bandwidth (bytes/s) from `dmidecode -t memory`: configured MT/s x 8 bytes x channels, with one channel per
/// populated DIMM up to 2 (AM5 / desktop dual channel). Needs root (benchd as a service); `None` otherwise.
pub fn dram_peak_bytes_per_s() -> Option<f64> {
    let out = Command::new("dmidecode").args(["-t", "memory"]).stderr(Stdio::null()).output().ok()?;
    parse_dram_peak(&String::from_utf8_lossy(&out.stdout))
}

pub fn parse_dram_peak(text: &str) -> Option<f64> {
    let mut speeds = Vec::new();
    for dev in text.split("Memory Device").skip(1) {
        let field = |k: &str| dev.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string()));
        if field("Size:").is_none_or(|s| s.starts_with("No Module")) {
            continue;
        }
        if let Some(mt) = field("Configured Memory Speed:").and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok()) {
            speeds.push(mt);
        }
    }
    let mt = speeds.iter().cloned().fold(f64::INFINITY, f64::min);
    (!speeds.is_empty() && mt.is_finite()).then(|| mt * 1e6 * 8.0 * speeds.len().min(2) as f64)
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// Decode reads every weight once per token: effective bandwidth = model bytes x decode tok/s, given in GB/s and GiB/s,
/// and as MBU (memory bandwidth utilization, effective / peak) of whatever holds the weights (the GPU's VRAM in gpu mode, DRAM in cpu mode). Estimates:
/// KV-cache reads are left out (small at this context), so the real figure is a little higher.
pub fn add_bandwidth(result: &mut Value, bytes: Option<u64>, mode: Option<Mode>) {
    let (Some(b), Some(tps)) = (bytes, result.pointer("/decode_tps/median").and_then(Value::as_f64)) else { return };
    let bps = b as f64 * tps;
    result["model_bytes"] = json!(b);
    result["decode_gbs_est"] = json!(round2(bps / 1e9));
    result["decode_gibs_est"] = json!(round2(bps / GIB));
    let peak: Option<(f64, &str)> = match mode {
        #[cfg(target_os = "linux")]
        Some(Mode::Gpu) => {
            let g = crate::gpu_nvml::NvGpu::new();
            (g.count() > 0).then(|| g.info(0)).and_then(|i| i.get("peak_mem_bandwidth_gbs_est").and_then(Value::as_f64)).map(|p| (p * 1e9, "vram"))
        }
        Some(Mode::Cpu) => dram_peak_bytes_per_s().map(|p| (p, "dram")),
        _ => None,
    };
    if let Some((p, what)) = peak {
        result["peak_gbs_est"] = json!(round2(p / 1e9));
        result["peak_gibs_est"] = json!(round2(p / GIB));
        result["peak_of"] = json!(what);
        // MBU, memory bandwidth utilization: effective / peak. The usual figure of merit for memory-bound decode.
        result["mbu_pct_est"] = json!(round2(bps / p * 100.0));
    }
}

// ====================================================================================================
// One whole bench (CLI and RPC share it) + the background job the app polls
// ====================================================================================================

#[derive(Debug, Clone, Default)]
pub struct RunOpts {
    /// "gpu" | "cpu" | "both" (built-in; default both) or, with `url`, the power side "gpu" | "cpu" | "none".
    pub mode: Option<String>,
    /// Link a running server instead of the built-in model.
    pub url: Option<String>,
    pub model_name: Option<String>,
    /// Built-in mode with another GGUF (not comparable with the built-in score).
    pub model: Option<PathBuf>,
    pub models_dir: Option<PathBuf>,
    pub server: Option<PathBuf>,
    pub download: bool,
    pub params: Params,
}

/// Whether the pinned built-in model file is already in `dir` (size check only; the run verifies the hash).
pub fn builtin_model_present(dir: &Path) -> bool {
    model_present(&BUILTIN, dir)
}

pub fn model_present(m: &BuiltinModel, dir: &Path) -> bool {
    std::fs::metadata(dir.join(m.file)).map(|md| md.len() == m.size).unwrap_or(false)
}

/// Run the bench as `o` describes. Each finished target is one JSON result.
pub fn run(o: &RunOpts, say: &mut dyn FnMut(&str)) -> Result<Vec<Value>, String> {
    let p = &o.params;
    let mut results = Vec::new();
    if let Some(url) = &o.url {
        let kind = detect_kind(url);
        let power = match o.mode.as_deref() {
            Some("cpu") => Some(Mode::Cpu),
            Some("none") => None,
            _ => Some(Mode::Gpu),
        };
        say(&format!("linked endpoint {url} ({kind})"));
        let mut r = bench(url, kind, o.model_name.as_deref(), p, power, say)?;
        let props = server_props(url);
        let bytes = props.get("model_path").and_then(Value::as_str).and_then(|m| model_bytes(Path::new(m)));
        add_bandwidth(&mut r, bytes, power);
        results.push(json!({ "target": "linked", "mode": "linked", "url": url, "server": props, "result": r }));
        return Ok(results);
    }
    let models_dir = o.models_dir.clone().unwrap_or_else(default_models_dir);
    let modes = match o.mode.as_deref() {
        Some("cpu") => vec![Mode::Cpu],
        Some("gpu") => vec![Mode::Gpu],
        None | Some("both") => vec![Mode::Gpu, Mode::Cpu],
        Some("split") => vec![Mode::Split],
        Some(x) => return Err(format!("mode {x}: use cpu, gpu, both or split")),
    };
    // split benches the MoE model (a dense model has no experts to move); the other modes the small built-in one.
    let pinned = if modes == [Mode::Split] { &BUILTIN_MOE } else { &BUILTIN };
    let model = match &o.model {
        Some(m) => m.clone(),
        None => ensure_model(pinned, &models_dir, o.download, say)?,
    };
    for mode in modes {
        let (bin, devs) = match find_llama_server(o.server.as_deref(), mode) {
            Ok(x) => x,
            Err(e) => {
                say(&format!("{} mode skipped: {e}", mode.as_str()));
                continue;
            }
        };
        let what = match mode {
            Mode::Cpu => "GPUs hidden".to_string(),
            Mode::Split => format!("{}; MoE experts in system RAM", devs.join("; ")),
            Mode::Gpu => devs.join("; "),
        };
        say(&format!("{} mode: {} ({what})", mode.as_str(), bin.display()));
        let ctx = (p.prefill_tokens + p.decode_tokens + 512).max(4096);
        let srv = ManagedServer::start(&bin, &model, mode, ctx, &models_dir.join("logs"))?;
        let mut r = bench(&srv.url, "llama.cpp", None, p, Some(mode), say)?;
        if mode == Mode::Split {
            // A MoE reads only its active experts per token, so file size x tok/s would overstate the bandwidth; and
            // the reads are split between VRAM and RAM. No effective GiB/s or MBU here (yet).
            r["bandwidth_note"] = json!("MoE: per-token reads are the active experts only, split between VRAM and RAM; not estimated");
        } else {
            add_bandwidth(&mut r, model_bytes(&model), Some(mode));
        }
        let name = o.model.as_ref().map(|m| m.display().to_string()).unwrap_or_else(|| pinned.name.to_string());
        results.push(json!({ "target": "builtin", "mode": mode.as_str(), "model": name, "llama_server": bin.display().to_string(), "devices": devs, "result": r }));
    }
    if results.is_empty() {
        return Err("nothing ran: no usable llama-server for the requested mode".into());
    }
    Ok(results)
}

struct Job {
    state: &'static str, // idle | running | done | failed
    started: Option<String>,
    finished: Option<String>,
    request: Value,
    lines: Vec<String>,
    results: Vec<Value>,
    /// The newest result per target ("gpu", "cpu", "linked"), kept across jobs so GPU and CPU can be read side by side.
    latest: Vec<(String, Value)>,
    error: Option<String>,
}

static JOB: std::sync::Mutex<Job> =
    std::sync::Mutex::new(Job { state: "idle", started: None, finished: None, request: Value::Null, lines: Vec::new(), results: Vec::new(), latest: Vec::new(), error: None });

fn now_ts() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Start a bench in the background (one at a time). The app polls `job_status`.
pub fn start_job(o: RunOpts) -> Result<(), String> {
    {
        let mut j = JOB.lock().unwrap_or_else(|e| e.into_inner());
        if j.state == "running" {
            return Err("an LLM bench is already running".into());
        }
        let latest = std::mem::take(&mut j.latest);
        *j = Job {
            state: "running",
            started: Some(now_ts()),
            finished: None,
            request: json!({ "mode": o.mode, "url": o.url, "runs": o.params.runs, "download": o.download }),
            lines: Vec::new(),
            results: Vec::new(),
            latest,
            error: None,
        };
        crate::log_info!("llm bench started: {}", j.request);
    }
    std::thread::spawn(move || {
        let mut say = |m: &str| {
            let mut j = JOB.lock().unwrap_or_else(|e| e.into_inner());
            if j.lines.len() < 200 {
                j.lines.push(m.to_string());
            }
        };
        let out = run(&o, &mut say);
        let mut j = JOB.lock().unwrap_or_else(|e| e.into_inner());
        j.finished = Some(now_ts());
        match out {
            Ok(r) => {
                for x in &r {
                    let key = x.get("mode").and_then(Value::as_str).unwrap_or("linked").to_string();
                    j.latest.retain(|(k, _)| *k != key);
                    j.latest.push((key, x.clone()));
                }
                j.latest.sort_by_key(|(k, _)| match k.as_str() { "gpu" => 0, "cpu" => 1, _ => 2 });
                crate::log_info!("llm bench done: {} result(s)", r.len());
                j.results = r;
                j.state = "done";
            }
            Err(e) => {
                crate::log_warn!("llm bench failed: {e}");
                j.error = Some(e);
                j.state = "failed";
            }
        }
    });
    Ok(())
}

/// The job as the app sees it, plus what it needs before a first run (is the model downloaded, which server would run).
pub fn job_status(models_dir: &Path) -> Value {
    let j = JOB.lock().unwrap_or_else(|e| e.into_inner());
    json!({
        "state": j.state, "started": j.started, "finished": j.finished, "request": j.request,
        "lines": j.lines, "results": j.results, "error": j.error,
        "latest": j.latest.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(),
        "builtin": { "name": BUILTIN.name, "size_bytes": BUILTIN.size, "downloaded": builtin_model_present(models_dir), "bench_set": BENCH_SET },
        "moe": { "name": BUILTIN_MOE.name, "size_bytes": BUILTIN_MOE.size, "downloaded": model_present(&BUILTIN_MOE, models_dir), "local_copy": find_local_copy(&BUILTIN_MOE).is_some() },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dram_peak_from_dmidecode() {
        let dmi = "Memory Device\n\tSize: 32 GiB\n\tSpeed: 4800 MT/s\n\tConfigured Memory Speed: 5600 MT/s\nMemory Device\n\tSize: No Module Installed\n\tConfigured Memory Speed: Unknown\nMemory Device\n\tSize: 32 GiB\n\tConfigured Memory Speed: 5600 MT/s\n";
        assert_eq!(parse_dram_peak(dmi), Some(5600e6 * 8.0 * 2.0), "2 DIMMs at 5600 = 89.6 GB/s");
        assert_eq!(parse_dram_peak(""), None);
        let mut r = json!({"decode_tps": {"median": 100.0}});
        add_bandwidth(&mut r, Some(1 << 30), None);
        assert_eq!(r["decode_gibs_est"], json!(100.0));
    }

    #[test]
    fn devices_and_urls() {
        let out = "load_backend: loaded CUDA backend\nAvailable devices:\n  CUDA0: NVIDIA GeForce RTX 4070 Ti SUPER (15972 MiB, 15615 MiB free)\n";
        assert_eq!(parse_list_devices(out), ["CUDA0: NVIDIA GeForce RTX 4070 Ti SUPER (15972 MiB, 15615 MiB free)"]);
        assert!(parse_list_devices("Available devices:\n  (none)\n").is_empty());
        assert_eq!(split_url("http://127.0.0.1:8080").unwrap(), ("127.0.0.1:8080".into(), "".into()));
        assert_eq!(split_url("http://box:9000/api/").unwrap(), ("box:9000".into(), "/api".into()));
        assert!(split_url("https://x").is_err());
    }

    #[test]
    fn stats_prompts_and_chunks() {
        let s = stat(&[3.0, 1.0, 2.0, 10.0]).unwrap();
        assert_eq!((s.median, s.min, s.max), (2.5, 1.0, 10.0));
        assert!(stat(&[]).is_none());
        assert_eq!(round_sig(0.0015237, 4), 0.001524);
        assert_eq!(round_sig(123.456, 4), 123.5);
        let p = prefill_prompt(2048);
        assert!(p.len() >= 8192 && p.ends_with("Answer:"));
        assert_eq!(prefill_prompt(2048), p, "the prompt is fixed");
        assert_eq!(dechunk(b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"), "hello world");
    }
}
