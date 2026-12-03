//! Linux: start an external tool as the user at the desktop, NOT as root.
//!
//! Why: benchd is a root systemd unit (it needs the SMU interface and efivarfs). A tool it starts directly would run as root,
//! with root's HOME and no access to the user's display, audio or session bus; and a stress tool has no business being root.
//! This is the Linux counterpart of `winsession::UserSessionSpawner`.
//!
//! Steps:
//! 1. Find the active graphical session: `loginctl list-sessions` then `loginctl show-session` per session, and pick one that
//!    is Active, class `user`, not remote, and not root (a root desktop session is REFUSED rather than run a tool as root).
//!    Graphical (`x11` / `wayland` / `mir`) beats a text console. If `loginctl` does not exist, the only non-system owner of
//!    a `/run/user/<uid>` directory is used.
//! 2. Look the uid up in the passwd database (name, gid, home, shell) and compute the supplementary groups (`getgrouplist`).
//! 3. `fork`/`exec` with `setgroups` + `setgid` + `setuid` (`pre_exec`, in the child before exec),
//!    a clean environment (HOME, USER, LOGNAME, SHELL, XDG_RUNTIME_DIR, DBUS_SESSION_BUS_ADDRESS, DISPLAY when known, PATH),
//!    the recipe's `env` on top, its own process group so `kill_tree` ends everything it started.
//!
//! With no session the spawn fails with a clear message (nothing falls back to running as root). Dropping privileges needs
//! root, so the spawn itself is only exercised by the installed service; discovery parsing and the environment are unit-tested,
//! and the spawn path is tested with the caller's own uid.

use crate::backends::{ChildProcess, Spawner};
use crate::spawn::StdChild;
use cb_types::Launch;
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

pub struct UserSessionSpawner;

/// Is this process root (effective uid 0)? Then tools must be started through [`UserSessionSpawner`].
pub fn running_as_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

/// What `loginctl show-session` tells about one session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: String,
    pub uid: u32,
    pub name: String,
    pub active: bool,
    pub class: String,
    /// `x11`, `wayland`, `mir`, `tty`, `unspecified`...
    pub kind: String,
    pub remote: bool,
    pub seat: Option<String>,
    pub display: Option<String>,
}

impl SessionInfo {
    pub fn graphical(&self) -> bool {
        matches!(self.kind.as_str(), "x11" | "wayland" | "mir")
    }
}

/// Session ids from `loginctl list-sessions --no-legend` (first column of each line).
pub fn parse_list_sessions(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.split_whitespace().next()).filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric())).map(str::to_string).collect()
}

/// Parse `loginctl show-session <id>` (`Key=Value` lines). Returns `None` when there is no usable `User=`.
pub fn parse_show_session(text: &str) -> Option<SessionInfo> {
    let mut s = SessionInfo::default();
    let mut have_uid = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k {
            "Id" => s.id = v.to_string(),
            // `User=1000` (some versions print `User=1000 (name)`-like text only in the human format)
            "User" => {
                if let Some(n) = v.split_whitespace().next().and_then(|n| n.parse::<u32>().ok()) {
                    s.uid = n;
                    have_uid = true;
                }
            }
            "Name" => s.name = v.to_string(),
            "Active" => s.active = v == "yes",
            "Class" => s.class = v.to_string(),
            "Type" => s.kind = v.to_string(),
            "Remote" => s.remote = v == "yes",
            "Seat" if !v.is_empty() => s.seat = Some(v.to_string()),
            "Display" if !v.is_empty() => s.display = Some(v.to_string()),
            _ => {}
        }
    }
    have_uid.then_some(s)
}

/// Choose the session to run tools in. Errors say what was missing, for the owner reading the run's failure.
pub fn pick_session(sessions: &[SessionInfo]) -> Result<SessionInfo, String> {
    if sessions.is_empty() {
        return Err("no user is logged in (loginctl lists no sessions)".into());
    }
    let user: Vec<&SessionInfo> = sessions.iter().filter(|s| s.class == "user" && !s.remote).collect();
    let active: Vec<&SessionInfo> = user.iter().copied().filter(|s| s.active).collect();
    if active.is_empty() {
        return Err(if user.is_empty() { "no local user session is logged in".into() } else { "no user session is active (the screen may be locked on another seat or the user switched away)".into() });
    }
    let non_root: Vec<&SessionInfo> = active.iter().copied().filter(|s| s.uid != 0).collect();
    if non_root.is_empty() {
        return Err("the only active session belongs to root; refusing to run a tool as root (log in as a normal user)".into());
    }
    // graphical first, then one on a seat, then the lowest uid/id for a stable answer
    let best = non_root.iter().min_by_key(|s| (!s.graphical(), s.seat.is_none(), s.uid, s.id.clone())).expect("non-empty");
    Ok((*best).clone())
}

/// Fallback when `loginctl` is missing: the single regular user (uid >= 1000) that owns a `/run/user/<uid>` directory.
pub fn pick_run_user(uids: &[u32]) -> Result<u32, String> {
    let mut v: Vec<u32> = uids.iter().copied().filter(|u| *u >= 1000 && *u != u32::MAX - 1).collect();
    v.sort_unstable();
    v.dedup();
    match v.as_slice() {
        [] => Err("no user has a /run/user/<uid> directory (nobody is logged in)".into()),
        [one] => Ok(*one),
        many => Err(format!("several users have a runtime directory ({many:?}) and loginctl is not available to tell which is at the desktop")),
    }
}

fn run_user_uids() -> Vec<u32> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/run/user") {
        for e in rd.flatten() {
            if let Some(n) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) {
                v.push(n);
            }
        }
    }
    v
}

fn loginctl(args: &[&str]) -> io::Result<String> {
    let out = Command::new("loginctl").args(args).stdin(Stdio::null()).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("loginctl {} failed ({}): {}", args.join(" "), out.status, String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The target of a spawn: who, and the desktop details for the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub uid: u32,
    pub display: Option<String>,
}

/// Discover the desktop user. `run` runs `loginctl` (a test double in tests); `fallback_uids` are the `/run/user` owners.
pub fn discover_with(run: &dyn Fn(&[&str]) -> io::Result<String>, fallback_uids: &[u32]) -> Result<Target, String> {
    match run(&["list-sessions", "--no-legend"]) {
        Ok(list) => {
            let mut sessions = Vec::new();
            for id in parse_list_sessions(&list) {
                match run(&["show-session", &id, "-p", "Id", "-p", "User", "-p", "Name", "-p", "Active", "-p", "Class", "-p", "Type", "-p", "Remote", "-p", "Seat", "-p", "Display"]) {
                    Ok(t) => sessions.extend(parse_show_session(&t)),
                    Err(_) => continue, // the session ended between the two calls
                }
            }
            let s = pick_session(&sessions)?;
            Ok(Target { uid: s.uid, display: s.display })
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => pick_run_user(fallback_uids).map(|uid| Target { uid, display: None }),
        Err(e) => Err(format!("cannot ask logind for the active session: {e}")),
    }
}

/// A passwd entry plus the user's groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub uid: u32,
    pub gid: u32,
    pub name: String,
    pub home: String,
    pub shell: String,
    pub groups: Vec<u32>,
}

pub fn lookup_account(uid: u32) -> io::Result<Account> {
    unsafe {
        let mut buf = vec![0u8; 16384];
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr() as *mut libc::c_char, buf.len(), &mut res);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        if res.is_null() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("uid {uid} has no passwd entry")));
        }
        let s = |p: *const libc::c_char| if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() };
        let name = s(pwd.pw_name);
        let gid = pwd.pw_gid;
        let cname = CString::new(name.clone()).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "user name has a NUL"))?;
        let mut n: libc::c_int = 64;
        let mut gids: Vec<libc::gid_t> = vec![0; n as usize];
        loop {
            let got = n;
            let r = libc::getgrouplist(cname.as_ptr(), gid, gids.as_mut_ptr(), &mut n);
            if r >= 0 {
                gids.truncate(n.max(0) as usize);
                break;
            }
            // too small: n now holds the needed size
            if n <= got {
                n = got * 2;
            }
            gids = vec![0; n as usize];
        }
        Ok(Account { uid, gid, name, home: s(pwd.pw_dir), shell: s(pwd.pw_shell), groups: gids })
    }
}

/// The environment a tool gets: a clean one for this user, then the recipe's own `env` on top.
/// `bus_exists`: whether `/run/user/<uid>/bus` is there (only then is `DBUS_SESSION_BUS_ADDRESS` set).
pub fn tool_env(acct: &Account, display: Option<&str>, bus_exists: bool, path: &str, recipe_env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut e = BTreeMap::new();
    e.insert("PATH".to_string(), path.to_string());
    e.insert("HOME".to_string(), acct.home.clone());
    e.insert("USER".to_string(), acct.name.clone());
    e.insert("LOGNAME".to_string(), acct.name.clone());
    if !acct.shell.is_empty() {
        e.insert("SHELL".to_string(), acct.shell.clone());
    }
    e.insert("XDG_RUNTIME_DIR".to_string(), format!("/run/user/{}", acct.uid));
    if bus_exists {
        e.insert("DBUS_SESSION_BUS_ADDRESS".to_string(), format!("unix:path=/run/user/{}/bus", acct.uid));
    }
    if let Some(d) = display {
        e.insert("DISPLAY".to_string(), d.to_string());
    }
    for (k, v) in recipe_env {
        e.insert(k.clone(), v.clone());
    }
    e
}

fn default_path() -> String {
    std::env::var("PATH").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/bin".to_string())
}

/// The desktop user, the same way the spawner finds it: `loginctl`, else the single `/run/user` owner.
pub fn discover() -> Result<Target, String> {
    discover_with(&loginctl, &run_user_uids())
}

/// Make an arbitrary `cmd` run as `acct` (used by the LLM bench for its llama-server): HOME/USER/LOGNAME/XDG_RUNTIME_DIR set,
/// and, when the caller is root, setgroups + setresgid + setresuid in the child before exec (as in `spawn_as`). The rest of the
/// caller's environment is kept, so per-command variables such as CUDA_VISIBLE_DEVICES still apply.
pub fn run_as(cmd: &mut Command, acct: &Account) {
    cmd.env("HOME", &acct.home)
        .env("USER", &acct.name)
        .env("LOGNAME", &acct.name)
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", acct.uid));
    let (uid, gid, groups) = (acct.uid, acct.gid, acct.groups.clone());
    let as_root = running_as_root();
    unsafe {
        cmd.pre_exec(move || {
            if as_root && libc::setgroups(groups.len() as _, groups.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::setresgid(gid, gid, gid) != 0 || libc::setresuid(uid, uid, uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Start `launch` as `acct`. Dropping privileges needs root; when the caller is not root only its own uid works and the
/// supplementary groups are left alone (setgroups would fail), which is what the tests use.
pub fn spawn_as(acct: &Account, display: Option<&str>, launch: &Launch) -> io::Result<Box<dyn ChildProcess>> {
    let mut cmd = Command::new(&launch.exe);
    let bus = std::path::Path::new(&format!("/run/user/{}/bus", acct.uid)).exists();
    cmd.args(&launch.args)
        .env_clear()
        .envs(tool_env(acct, display, bus, &default_path(), &launch.env))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !launch.cwd.is_empty() {
        cmd.current_dir(&launch.cwd);
    }
    // Done in the child between fork and exec (std's Command::groups is unstable). Order matters: groups first, then gid,
    // then uid last, because after setuid the process may no longer change either. All three ids are set (real, effective,
    // saved) so root cannot be regained.
    let (uid, gid, groups) = (acct.uid, acct.gid, acct.groups.clone());
    let as_root = running_as_root();
    unsafe {
        cmd.pre_exec(move || {
            if as_root && libc::setgroups(groups.len() as _, groups.as_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::setresgid(gid, gid, gid) != 0 || libc::setresuid(uid, uid, uid) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.process_group(0);
    let child = cmd.spawn().map_err(|e| io::Error::new(e.kind(), format!("could not start {} as {} (uid {}): {e}", launch.exe, acct.name, acct.uid)))?;
    Ok(Box::new(StdChild::new(child)))
}

impl Spawner for UserSessionSpawner {
    fn spawn(&self, launch: &Launch) -> io::Result<Box<dyn ChildProcess>> {
        let target = discover_with(&loginctl, &run_user_uids()).map_err(|e| io::Error::new(io::ErrorKind::NotFound, format!("no desktop user to run the tool as: {e}")))?;
        let acct = lookup_account(target.uid)?;
        if acct.uid == 0 {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "refusing to run a tool as root"));
        }
        spawn_as(&acct, target.display.as_deref(), launch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "      2 1000 alice seat0  tty2  \n     c1 0    root    -      -     \n";
    const S2: &str = "Id=2\nUser=1000\nName=alice\nActive=yes\nClass=user\nType=wayland\nRemote=no\nSeat=seat0\nDisplay=\n";
    const S_X11: &str = "Id=3\nUser=1001\nName=kid\nActive=yes\nClass=user\nType=x11\nRemote=no\nSeat=seat0\nDisplay=:0\n";
    const S_SSH: &str = "Id=7\nUser=1002\nName=remote\nActive=yes\nClass=user\nType=tty\nRemote=yes\nSeat=\nDisplay=\n";
    const S_GREETER: &str = "Id=c1\nUser=968\nName=sddm\nActive=yes\nClass=greeter\nType=wayland\nRemote=no\nSeat=seat0\nDisplay=\n";
    const S_ROOT: &str = "Id=c2\nUser=0\nName=root\nActive=yes\nClass=user\nType=tty\nRemote=no\nSeat=seat0\nDisplay=\n";

    fn s(t: &str) -> SessionInfo {
        parse_show_session(t).unwrap()
    }

    #[test]
    fn parses_list_and_show_session() {
        assert_eq!(parse_list_sessions(LIST), vec!["2", "c1"]);
        assert!(parse_list_sessions("").is_empty());
        let w = s(S2);
        assert_eq!((w.id.as_str(), w.uid, w.name.as_str(), w.active, w.class.as_str(), w.kind.as_str(), w.remote), ("2", 1000, "alice", true, "user", "wayland", false));
        assert_eq!(w.seat.as_deref(), Some("seat0"));
        assert_eq!(w.display, None, "an empty Display= is no display");
        assert!(w.graphical());
        assert_eq!(s(S_X11).display.as_deref(), Some(":0"));
        assert!(parse_show_session("Id=9\nName=x\n").is_none(), "no User=: unusable");
    }

    #[test]
    fn picks_the_active_local_graphical_non_root_session() {
        let picked = pick_session(&[s(S_ROOT), s(S_SSH), s(S_GREETER), s(S2)]).unwrap();
        assert_eq!(picked.uid, 1000);
        // two graphical users: the lower uid, deterministic
        assert_eq!(pick_session(&[s(S_X11), s(S2)]).unwrap().uid, 1000);
        // a graphical session beats a text console of another user
        let tty = SessionInfo { id: "9".into(), uid: 999, kind: "tty".into(), ..s(S2) };
        assert_eq!(pick_session(&[tty, s(S_X11)]).unwrap().uid, 1001);
    }

    #[test]
    fn refuses_instead_of_guessing() {
        assert!(pick_session(&[]).unwrap_err().contains("no user is logged in"));
        assert!(pick_session(&[s(S_SSH)]).unwrap_err().contains("no local user session"));
        let e = pick_session(&[SessionInfo { active: false, ..s(S2) }]).unwrap_err();
        assert!(e.contains("no user session is active"), "{e}");
        let e = pick_session(&[s(S_ROOT)]).unwrap_err();
        assert!(e.contains("refusing") && e.contains("root"), "{e}");
        let e = pick_session(&[s(S_GREETER)]).unwrap_err();
        assert!(e.contains("no local user session"), "greeter class is not a user session: {e}");
    }

    #[test]
    fn run_user_fallback_needs_exactly_one_regular_user() {
        assert_eq!(pick_run_user(&[0, 1000, 1000]).unwrap(), 1000);
        assert!(pick_run_user(&[0, 975]).unwrap_err().contains("nobody is logged in"));
        assert!(pick_run_user(&[1000, 1001]).unwrap_err().contains("several"));
    }

    #[test]
    fn discovery_runs_loginctl_and_falls_back_only_when_it_is_missing() {
        let fake = |args: &[&str]| -> io::Result<String> {
            match args[0] {
                "list-sessions" => Ok(LIST.to_string()),
                "show-session" => Ok(if args[1] == "2" { S2.to_string() } else { S_ROOT.to_string() }),
                _ => Err(io::Error::other("unexpected")),
            }
        };
        assert_eq!(discover_with(&fake, &[]).unwrap(), Target { uid: 1000, display: None });
        let missing = |_: &[&str]| -> io::Result<String> { Err(io::Error::new(io::ErrorKind::NotFound, "no loginctl")) };
        assert_eq!(discover_with(&missing, &[0, 1000]).unwrap().uid, 1000);
        // loginctl works but says nobody is logged in: that is the answer, no fallback to /run/user
        let empty = |_: &[&str]| -> io::Result<String> { Ok(String::new()) };
        assert!(discover_with(&empty, &[1000]).unwrap_err().contains("no user is logged in"));
        let broken = |_: &[&str]| -> io::Result<String> { Err(io::Error::other("bus down")) };
        assert!(discover_with(&broken, &[1000]).unwrap_err().contains("bus down"));
    }

    #[test]
    fn tool_env_is_clean_and_the_recipe_wins() {
        let acct = Account { uid: 1000, gid: 1000, name: "alice".into(), home: "/home/alice".into(), shell: "/usr/bin/fish".into(), groups: vec![1000, 998] };
        let recipe = BTreeMap::from([("DOTNET_ROLL_FORWARD".to_string(), "Major".to_string()), ("HOME".to_string(), "/elsewhere".to_string())]);
        let e = tool_env(&acct, Some(":0"), true, "/usr/bin", &recipe);
        assert_eq!(e["USER"], "alice");
        assert_eq!(e["XDG_RUNTIME_DIR"], "/run/user/1000");
        assert_eq!(e["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/run/user/1000/bus");
        assert_eq!(e["DISPLAY"], ":0");
        assert_eq!(e["HOME"], "/elsewhere", "the approved recipe's env is applied last");
        assert_eq!(e["DOTNET_ROLL_FORWARD"], "Major");
        let e = tool_env(&acct, None, false, "/usr/bin", &BTreeMap::new());
        assert!(!e.contains_key("DISPLAY") && !e.contains_key("DBUS_SESSION_BUS_ADDRESS"));
        assert!(!e.contains_key("INVOCATION_ID"), "benchd's own environment does not leak");
    }

    #[test]
    fn looks_up_the_current_user() {
        let uid = unsafe { libc::geteuid() };
        let a = lookup_account(uid).expect("the test user has a passwd entry");
        assert_eq!(a.uid, uid);
        assert!(!a.name.is_empty() && !a.home.is_empty());
        assert!(a.groups.contains(&a.gid), "the primary group is in the list");
        assert!(lookup_account(4_000_000_123).is_err());
    }

    #[test]
    fn spawn_runs_the_tool_with_the_users_environment_and_kill_tree_ends_it() {
        // Same uid as the test process, so no root is needed; this exercises env, cwd, stdio and the process group.
        let uid = unsafe { libc::geteuid() };
        let acct = lookup_account(uid).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out.txt");
        let launch = Launch {
            exe: "/bin/sh".into(),
            args: vec!["-c".into(), format!("echo \"$USER $HOME $CB_X $PWD\" > {}; sleep 60 & wait", out.display())],
            cwd: dir.path().to_string_lossy().into_owned(),
            env: BTreeMap::from([("CB_X".to_string(), "yes".to_string())]),
        };
        let mut child = spawn_as(&acct, None, &launch).expect("spawn");
        let pid = child.id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !out.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.contains(&acct.name) && text.contains(&acct.home) && text.contains("yes"), "{text}");
        assert!(crate::spawn::pid_alive(pid));
        child.kill_tree().unwrap();
        assert!(!crate::spawn::pid_alive(pid) || child.try_wait().is_ok());
        // a missing program says who it was to run as
        let e = spawn_as(&acct, None, &Launch { exe: "/nonexistent/tool".into(), args: vec![], cwd: String::new(), env: BTreeMap::new() }).err().expect("fails");
        assert!(e.to_string().contains(&acct.name), "{e}");
    }

    /// Reads this machine's logind (read-only). `cargo test -p cb-bench usersession -- --ignored --nocapture`
    #[test]
    #[ignore = "asks the real loginctl"]
    fn discovers_this_desktop() {
        let t = discover_with(&loginctl, &run_user_uids()).expect("a desktop session");
        let a = lookup_account(t.uid).unwrap();
        println!("{t:?} -> {a:?}");
    }
}
