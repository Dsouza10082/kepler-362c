//! User-controlled start at login.
#[cfg(target_os = "macos")]
pub use mac::{configure, settings, status};
#[cfg(windows)]
pub use windows::{configure, settings, status};

#[cfg(target_os = "macos")]
mod mac {
    use anyhow::{Result, ensure};
    use smappservice_rs::{AppService, ServiceStatus, ServiceType};

    pub fn status() -> ServiceStatus {
        AppService::new(ServiceType::MainApp).status()
    }

    pub fn configure(enabled: bool) -> Result<ServiceStatus> {
        ensure!(
            std::env::current_exe()?.ends_with("Contents/MacOS/kepler-362c"),
            "Open the packaged app to configure login."
        );
        let service = AppService::new(ServiceType::MainApp);
        match (enabled, service.status()) {
            (true, ServiceStatus::NotRegistered | ServiceStatus::NotFound) => service.register()?,
            (false, ServiceStatus::Enabled | ServiceStatus::RequiresApproval) => {
                service.unregister()?
            }
            _ => {}
        }
        Ok(service.status())
    }

    pub fn settings(ui: &mut eframe::egui::Ui) -> Result<()> {
        match status() {
            ServiceStatus::RequiresApproval => {
                if ui.button("Review in Login Items…").clicked() {
                    AppService::open_system_settings_login_items()
                }
            }
            state => {
                let mut enabled = state == ServiceStatus::Enabled;
                if ui.checkbox(&mut enabled, "Open at login").changed() {
                    configure(enabled)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use anyhow::{Result, ensure};
    use std::{fmt, io};
    use winreg::{RegKey, enums::HKEY_CURRENT_USER};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Task Manager records a startup entry the user disabled here.
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "Kepler-362c";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Status {
        NotRegistered,
        Enabled,
        /// Registered, but disabled in Task Manager. Kepler never turns it back on.
        RequiresApproval,
    }

    impl fmt::Display for Status {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(match self {
                Self::NotRegistered => "Not registered",
                Self::Enabled => "Enabled",
                Self::RequiresApproval => "Disabled in Task Manager",
            })
        }
    }

    fn state(registered: bool, approval: Option<&[u8]>) -> Status {
        match (registered, approval.and_then(|bytes| bytes.first())) {
            (false, _) => Status::NotRegistered,
            // An odd first byte means disabled.
            (true, Some(first)) if first % 2 == 1 => Status::RequiresApproval,
            _ => Status::Enabled,
        }
    }

    pub fn status() -> Status {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let registered = user
            .open_subkey(RUN)
            .and_then(|key| key.get_value::<String, _>(NAME))
            .is_ok();
        let approval = user
            .open_subkey(APPROVED)
            .and_then(|key| key.get_raw_value(NAME))
            .ok();
        state(registered, approval.as_ref().map(|value| &*value.bytes))
    }

    pub fn configure(enabled: bool) -> Result<Status> {
        let exe = std::env::current_exe()?;
        ensure!(
            exe.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("kepler-362c.exe")),
            "Open the installed app to configure login."
        );
        let (run, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN)?;
        if enabled {
            if status() == Status::NotRegistered {
                run.set_value(NAME, &format!("\"{}\"", exe.display()))?;
            }
        } else if let Err(e) = run.delete_value(NAME)
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        Ok(status())
    }

    pub fn settings(ui: &mut eframe::egui::Ui) -> Result<()> {
        match status() {
            Status::RequiresApproval => {
                if ui.button("Review in Startup Apps…").clicked() {
                    crate::platform::explorer()
                        .arg("ms-settings:startupapps")
                        .status()?;
                }
            }
            state => {
                let mut enabled = state == Status::Enabled;
                if ui.checkbox(&mut enabled, "Open at login").changed() {
                    configure(enabled)?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn reads_the_task_manager_decision() {
        assert_eq!(state(false, Some(&[3])), Status::NotRegistered);
        assert_eq!(state(true, None), Status::Enabled);
        assert_eq!(state(true, Some(&[2, 0])), Status::Enabled);
        assert_eq!(state(true, Some(&[3, 0])), Status::RequiresApproval);
    }
}
