//! Windows service shell: the SCM entry point (`benchd service`) and `install` / `uninstall`.
//!
//! NOT exercised by the automated tests: registering a service needs an elevated token and changes the machine.
//! `install --dry-run` and `uninstall --dry-run` print the plan without touching anything.

use crate::paths::DataDir;
use crate::run::{run_daemon, Endpoint, RunOptions};
use crate::util;
use std::ffi::OsString;
use std::sync::Mutex;
use std::time::Duration;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

pub const SERVICE_NAME: &str = "CurveBench";
pub const DISPLAY_NAME: &str = "Curve Bench helper";
pub const DESCRIPTION: &str = "Curve Bench privileged helper (benchd): reads Ryzen sensors and tuning state for the Curve Bench app. Read-only in v1.";

define_windows_service!(ffi_service_main, service_main);

/// Hand the process to the Service Control Manager. Fails with error 1063 when started from a console instead of by the SCM.
pub fn run_as_service() -> Result<(), String> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main).map_err(|e| {
        format!("could not connect to the Service Control Manager ({e}). `benchd service` is only meant to be started by Windows; use `benchd run --console` for a foreground run.")
    })
}

fn service_main(_args: Vec<OsString>) {
    if let Err(e) = run_service() {
        log_error!("service stopped with an error: {e}");
    }
}

fn status(state: ServiceState, accept: ServiceControlAccept, exit: ServiceExitCode) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: exit,
        checkpoint: 0,
        wait_hint: if matches!(state, ServiceState::StartPending | ServiceState::StopPending) { Duration::from_secs(15) } else { Duration::default() },
        process_id: None,
    }
}

fn run_service() -> Result<(), String> {
    let data_dir = DataDir::default_for_os();
    let _ = data_dir.ensure();
    util::init_log(Some(&data_dir.log_file()), false);

    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let stop_tx = Mutex::new(Some(stop_tx));
    let handler = move |ctl| match ctl {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            if let Some(tx) = stop_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let handle = service_control_handler::register(SERVICE_NAME, handler).map_err(|e| format!("cannot register the control handler: {e}"))?;
    let none = ServiceControlAccept::empty();
    let _ = handle.set_service_status(status(ServiceState::StartPending, none, ServiceExitCode::Win32(0)));

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(|e| format!("cannot start the async runtime: {e}"))?;
    let mut opts = RunOptions::new(data_dir, Endpoint::default_for_os());
    opts.secure_data_dir = true;
    opts.allow_current_user = false; // a service has no "invoking user"; the owner comes from owner.sid only
    opts.as_service = true; // external test tools start in the logged-in user's session, not as SYSTEM

    let _ = handle.set_service_status(status(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN, ServiceExitCode::Win32(0)));
    log_info!("service running");
    let result = rt.block_on(run_daemon(opts, async {
        let _ = stop_rx.await;
    }));
    let _ = handle.set_service_status(status(ServiceState::StopPending, none, ServiceExitCode::Win32(0)));
    let exit = if result.is_ok() { ServiceExitCode::Win32(0) } else { ServiceExitCode::ServiceSpecific(1) };
    let _ = handle.set_service_status(status(ServiceState::Stopped, none, exit));
    result
}

// ====================================================================================================
// install / uninstall
// ====================================================================================================

#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    pub owner_sid: Option<String>,
    pub dry_run: bool,
    pub no_start: bool,
}

/// Who owns the pipe: the explicit `--owner-sid`, else the user running `install`. A SYSTEM-like token is refused (the installer
/// must be launched by the real user, or told who with `--owner-sid`).
pub fn resolve_install_owner(explicit: Option<&str>) -> Result<String, String> {
    let sid = match explicit {
        Some(s) => s.to_string(),
        None => crate::acl::current_user_sid().map_err(|e| format!("cannot read the current user's SID: {e}"))?,
    };
    if !crate::acl::valid_sid(&sid) {
        return Err(format!("{sid:?} is not a valid SID"));
    }
    if ["S-1-5-18", "S-1-5-19", "S-1-5-20"].contains(&sid.as_str()) {
        return Err("the installing token is a system account; pass --owner-sid <SID of the user who will run Curve Bench>".into());
    }
    Ok(sid)
}

pub fn install(o: &InstallOptions) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find benchd.exe: {e}"))?;
    let owner = resolve_install_owner(o.owner_sid.as_deref())?;
    let data = DataDir::default_for_os();
    println!("install plan:");
    println!("  service      {SERVICE_NAME} ({DISPLAY_NAME})");
    println!("  binary       {} service", exe.display());
    println!("  account      LocalSystem, start type: automatic, restart on failure (5 s, 5 s, 30 s)");
    println!("  data folder  {} (ACL: SYSTEM and Administrators only)", data.root.display());
    println!("  owner SID    {owner} -> {}", data.owner_sid().display());
    println!("  start now    {}", if o.no_start { "no" } else { "yes" });
    if o.dry_run {
        println!("dry run: nothing was changed");
        return Ok(());
    }

    data.ensure().map_err(|e| format!("cannot create {}: {e} (is this an elevated prompt?)", data.root.display()))?;
    crate::acl::secure_dir(data.root(), None).map_err(|e| format!("cannot secure {}: {e}", data.root.display()))?;
    util::atomic_write(&data.owner_sid(), owner.as_bytes()).map_err(|e| format!("cannot write {}: {e}", data.owner_sid().display()))?;

    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE)
        .map_err(|e| format!("cannot open the Service Control Manager: {e} (an elevated prompt is required)"))?;
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let service = manager
        .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS)
        .map_err(|e| format!("cannot create the service: {e}"))?;
    service.set_description(DESCRIPTION).map_err(|e| format!("cannot set the description: {e}"))?;
    let restart = |secs| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(secs) };
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 3600)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(5), restart(5), restart(30)]),
        })
        .map_err(|e| format!("cannot set the failure actions: {e}"))?;
    if !o.no_start {
        service.start::<&str>(&[]).map_err(|e| format!("service created but could not start: {e}"))?;
    }
    println!("installed");
    Ok(())
}

/// Stop and remove the service. The data folder (ledger, stats, recipes, owner.sid) is left alone.
pub fn uninstall(dry_run: bool) -> Result<(), String> {
    println!("uninstall plan: stop service {SERVICE_NAME} if running, delete it, keep {}", DataDir::default_for_os().root.display());
    if dry_run {
        println!("dry run: nothing was changed");
        return Ok(());
    }
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| format!("cannot open the Service Control Manager: {e} (an elevated prompt is required)"))?;
    let service = match manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE) {
        Ok(s) => s,
        Err(e) => {
            // 1060 = ERROR_SERVICE_DOES_NOT_EXIST: nothing to do, which is fine for an uninstaller.
            if let windows_service::Error::Winapi(io) = &e {
                if io.raw_os_error() == Some(1060) {
                    println!("service {SERVICE_NAME} is not installed");
                    return Ok(());
                }
            }
            return Err(format!("cannot open the service: {e}"));
        }
    };
    if service.query_status().map_err(|e| format!("cannot query the service: {e}"))?.current_state != ServiceState::Stopped {
        let _ = service.stop();
        for _ in 0..40 {
            if service.query_status().map(|s| s.current_state == ServiceState::Stopped).unwrap_or(true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    service.delete().map_err(|e| format!("cannot delete the service: {e}"))?;
    println!("uninstalled (data folder kept)");
    Ok(())
}
