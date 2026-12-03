//! Windows service plumbing (windows-service crate).

use std::ffi::OsString;
use std::time::Duration;
use tokio::sync::watch;
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode, ServiceInfo,
    ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};

use crate::SERVICE_NAME;

const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;
/// ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: the exe was started from a console.
const NOT_STARTED_BY_SCM: i32 = 1063;

define_windows_service!(ffi_service_main, service_main);

pub fn dispatch() {
    if let Err(e) = service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        if let windows_service::Error::Winapi(io) = &e {
            if io.raw_os_error() == Some(NOT_STARTED_BY_SCM) {
                eprintln!("nlm-service must be started by the Service Control Manager.");
                eprintln!("For development use: nlm-service --console");
                std::process::exit(2);
            }
        }
        eprintln!("service dispatcher failed: {e}");
        std::process::exit(1);
    }
}

fn status(state: ServiceState, accept: ServiceControlAccept, exit: u32, wait: Duration) -> ServiceStatus {
    ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(exit),
        checkpoint: 0,
        wait_hint: wait,
        process_id: None,
    }
}

fn service_main(_args: Vec<OsString>) {
    let (tx, rx) = watch::channel(false);
    let handler = move |ev: ServiceControl| match ev {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(handle) = service_control_handler::register(SERVICE_NAME, handler) else {
        return;
    };
    let _ = handle.set_service_status(status(
        ServiceState::StartPending,
        ServiceControlAccept::empty(),
        0,
        Duration::from_secs(10),
    ));

    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(_) => {
            let _ = handle.set_service_status(status(
                ServiceState::Stopped,
                ServiceControlAccept::empty(),
                1,
                Duration::ZERO,
            ));
            return;
        }
    };
    let _ = handle.set_service_status(status(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        0,
        Duration::ZERO,
    ));
    // On stop: tell the SCM to wait (a network change may still be finishing, see
    // App::wait_network_idle), instead of the default timeout.
    {
        let mut stop = rx.clone();
        rt.spawn(async move {
            if stop.changed().await.is_ok() {
                let _ = handle.set_service_status(status(
                    ServiceState::StopPending,
                    ServiceControlAccept::empty(),
                    0,
                    Duration::from_secs(70),
                ));
            }
        });
    }
    let result = rt.block_on(crate::run(false, rx));
    let code = match result {
        Ok(()) => 0,
        Err(e) => {
            log::error!("service failed: {e}");
            log::logger().flush();
            1
        }
    };
    let _ = handle.set_service_status(status(
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        code,
        Duration::ZERO,
    ));
}

pub fn install() {
    let r = (|| -> windows_service::Result<()> {
        let manager = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        )?;
        let exe = std::env::current_exe().map_err(windows_service::Error::Winapi)?;
        let info = ServiceInfo {
            name: OsString::from(SERVICE_NAME),
            display_name: OsString::from("NasLanManager"),
            service_type: SERVICE_TYPE,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe,
            launch_arguments: vec![],
            dependencies: vec![],
            account_name: None, // LocalSystem
            account_password: None,
        };
        let service = manager.create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)?;
        service.set_description(
            "Direct-attached NAS: DHCP / WinNAT, notification center and forwarding, NAS and UPS monitoring.",
        )?;
        service.start::<&str>(&[])?;
        Ok(())
    })();
    match r {
        Ok(()) => println!("service '{SERVICE_NAME}' installed and started"),
        Err(e) => {
            eprintln!("install failed: {e} (run from an elevated prompt)");
            std::process::exit(1);
        }
    }
}

pub fn uninstall() {
    let r = (|| -> windows_service::Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
        let service = manager.open_service(
            SERVICE_NAME,
            ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
        )?;
        if service.query_status()?.current_state != ServiceState::Stopped {
            let _ = service.stop();
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(200));
                if service.query_status()?.current_state == ServiceState::Stopped {
                    break;
                }
            }
        }
        service.delete()?;
        Ok(())
    })();
    match r {
        Ok(()) => println!("service '{SERVICE_NAME}' removed (data in %ProgramData%\\{SERVICE_NAME} was kept)"),
        Err(e) => {
            eprintln!("uninstall failed: {e} (run from an elevated prompt)");
            std::process::exit(1);
        }
    }
}
