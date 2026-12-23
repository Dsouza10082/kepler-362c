#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};

const ESTADOS: [&str; 7] = [
    "repouso", "analise", "execucao", "vulnerabilidade_encontrada",
    "alerta", "tentativa_invasao", "conclusao",
];

fn posicionar(janela: &WebviewWindow, aberto: bool) -> tauri::Result<()> {
    let (w, h) = if aberto { (368.0, 648.0) } else { (80.0, 80.0) };
    if let Some(monitor) = janela.primary_monitor()? {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let px = |d: f64| (d * scale).round() as u32;
        let margem = px(12.0);
        let width = px(w).min(area.size.width.saturating_sub(2 * margem).max(1));
        let height = px(h).min(area.size.height.saturating_sub(2 * margem).max(1));
        let x = area.position.x + area.size.width.saturating_sub(width + margem) as i32;
        let y = area.position.y + area.size.height.saturating_sub(height + margem) as i32;
        janela.set_size(PhysicalSize::new(width, height))?;
        janela.set_position(PhysicalPosition::new(x, y))?;
    } else {
        janela.set_size(tauri::LogicalSize::new(w, h))?;
    }
    Ok(())
}

#[tauri::command]
fn painel(window: WebviewWindow, aberto: bool) -> Result<(), String> {
    posicionar(&window, aberto).map_err(|e| e.to_string())
}

#[tauri::command]
fn simular(window: WebviewWindow, estado: String) -> Result<(), String> {
    if !ESTADOS.contains(&estado.as_str()) {
        return Err("Estado inválido".to_owned());
    }
    window.emit("xtended:estado", estado).map_err(|e| e.to_string())
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let janela = app.get_webview_window("main").expect("Janela principal ausente");
            posicionar(&janela, false)?;
            janela.show()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![painel, simular])
        .run(tauri::generate_context!())
        .expect("Falha ao iniciar a demonstração do Xtended");
}
