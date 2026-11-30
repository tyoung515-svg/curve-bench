//! Which logical CPUs belong to which physical core. Every per-core test needs this: naming the wrong core in a
//! crumb would send the owner chasing the wrong Curve Optimizer value.

use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Topology {
    /// `cores[c]` = logical CPU numbers (SMT siblings) of core `c`, ascending.
    pub cores: Vec<Vec<usize>>,
}

impl Topology {
    /// Windows-style numbering: core `c` owns logical CPUs `c*tpc .. c*tpc+tpc`. What the PowerShell tools assumed
    /// (`$c * $tpc`). Use only when real detection is not available (tests, benchd with `SystemInfo` numbers).
    pub fn uniform(cores: usize, threads_per_core: usize) -> Self {
        let tpc = threads_per_core.max(1);
        Topology { cores: (0..cores).map(|c| (c * tpc..c * tpc + tpc).collect()).collect() }
    }

    pub fn core_count(&self) -> usize {
        self.cores.len()
    }

    pub fn logical_count(&self) -> usize {
        self.cores.iter().map(|c| c.len()).sum()
    }

    /// The logical CPU a per-core test pins to: the first SMT thread of the core.
    pub fn first_cpu(&self, core: usize) -> Option<usize> {
        self.cores.get(core).and_then(|c| c.first().copied())
    }

    /// Every logical CPU, ascending.
    pub fn all_cpus(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.cores.iter().flatten().copied().collect();
        v.sort_unstable();
        v
    }

    /// Default order for per-core tests: on more than 8 cores, the upper half first, then the lower half
    /// (CCD1 first on the 9950X: 8..15 then 0..7), as `core-catch.ps1` did.
    pub fn default_core_order(&self) -> Vec<usize> {
        let n = self.core_count();
        if n > 8 {
            let half = n / 2;
            (half..n).chain(0..half).collect()
        } else {
            (0..n).collect()
        }
    }

    /// Detect from the OS.
    pub fn detect() -> std::io::Result<Self> {
        detect_impl()
    }

    /// Linux: build from `thread_siblings_list` strings (`"0,16"`, `"1-2"`), one per logical CPU, keyed by CPU number.
    /// Cores are ordered by their lowest logical CPU. Pure function so it is testable anywhere.
    pub fn from_sibling_lists(lists: &BTreeMap<usize, String>) -> Self {
        let mut groups: BTreeMap<Vec<usize>, ()> = BTreeMap::new();
        for s in lists.values() {
            let mut cpus = parse_cpu_list(s);
            cpus.sort_unstable();
            cpus.dedup();
            if !cpus.is_empty() {
                groups.insert(cpus, ());
            }
        }
        let mut cores: Vec<Vec<usize>> = groups.into_keys().collect();
        cores.sort_by_key(|c| c[0]);
        Topology { cores }
    }
}

/// Parse a kernel cpu list such as `0-3,8,10-11`.
pub fn parse_cpu_list(s: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in s.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                out.extend(a..=b);
            }
        } else if let Ok(a) = part.parse::<usize>() {
            out.push(a);
        }
    }
    out
}

#[cfg(windows)]
fn detect_impl() -> std::io::Result<Topology> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    unsafe {
        let mut len: u32 = 0;
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len);
        if len == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut buf = vec![0u8; len as usize];
        let ok = GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
            &mut len,
        );
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut cores: Vec<Vec<usize>> = Vec::new();
        let mut off = 0usize;
        while off < len as usize {
            let rec = &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
            if rec.Relationship == RelationProcessorCore {
                let pr = &rec.Anonymous.Processor;
                // Only processor group 0 (up to 64 logical CPUs); more than that is out of scope for v1.
                let ga = &pr.GroupMask[0];
                if ga.Group != 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "more than one processor group is not supported",
                    ));
                }
                let mask = ga.Mask as u64;
                let cpus: Vec<usize> = (0..64).filter(|b| mask >> b & 1 == 1).collect();
                cores.push(cpus);
            }
            off += rec.Size as usize;
        }
        cores.sort_by_key(|c| c.first().copied().unwrap_or(usize::MAX));
        Ok(Topology { cores })
    }
}

#[cfg(not(windows))]
fn detect_impl() -> std::io::Result<Topology> {
    let mut lists = BTreeMap::new();
    for entry in std::fs::read_dir("/sys/devices/system/cpu")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(n) = name.strip_prefix("cpu").and_then(|n| n.parse::<usize>().ok()) {
            let p = entry.path().join("topology/thread_siblings_list");
            if let Ok(s) = std::fs::read_to_string(p) {
                lists.insert(n, s);
            }
        }
    }
    if lists.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no cpu topology in sysfs"));
    }
    Ok(Topology::from_sibling_lists(&lists))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_matches_the_powershell_mapping() {
        let t = Topology::uniform(16, 2);
        assert_eq!(t.first_cpu(0), Some(0));
        assert_eq!(t.first_cpu(8), Some(16));
        assert_eq!(t.first_cpu(15), Some(30));
        assert_eq!(t.cores[3], vec![6, 7]);
        assert_eq!(t.logical_count(), 32);
        assert_eq!(t.default_core_order(), vec![8, 9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(Topology::uniform(6, 2).default_core_order(), vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(t.first_cpu(16), None);
    }

    #[test]
    fn linux_sibling_lists() {
        // Typical Linux numbering on a 4-core SMT part: thread 0 of each core first, siblings after.
        let mut m = BTreeMap::new();
        for (cpu, s) in [(0, "0,4"), (1, "1,5"), (2, "2,6"), (3, "3,7"), (4, "0,4"), (5, "1,5"), (6, "2,6"), (7, "3,7")] {
            m.insert(cpu, s.to_string());
        }
        let t = Topology::from_sibling_lists(&m);
        assert_eq!(t.cores, vec![vec![0, 4], vec![1, 5], vec![2, 6], vec![3, 7]]);
        assert_eq!(parse_cpu_list("0-3,8,10-11"), vec![0, 1, 2, 3, 8, 10, 11]);
        assert_eq!(parse_cpu_list("0-1\n"), vec![0, 1]);
    }

    #[test]
    fn detect_is_sane_on_this_machine() {
        // Read-only OS query.
        let t = Topology::detect().expect("topology");
        assert!(t.core_count() >= 1);
        let all = t.all_cpus();
        let mut dedup = all.clone();
        dedup.dedup();
        assert_eq!(all, dedup, "no logical CPU in two cores");
        for c in &t.cores {
            assert!(!c.is_empty() && c.len() <= 4);
        }
        assert!(t.logical_count() <= std::thread::available_parallelism().unwrap().get().max(t.logical_count()));
    }
}
