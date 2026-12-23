//! User-controlled macOS login item for the signed main app.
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
