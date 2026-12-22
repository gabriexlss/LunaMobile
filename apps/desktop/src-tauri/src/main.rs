#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(any(feature = "tauri-runtime", target_os = "windows"))]
    {
        luna_desktop_lib::tauri_commands::run_tauri_app();
    }

    #[cfg(not(any(feature = "tauri-runtime", target_os = "windows")))]
    {
        let state = luna_desktop_lib::DesktopAppState::open_default();
        let net = luna_desktop_lib::get_network_addresses().unwrap_or_default();
        match luna_desktop_lib::get_dashboard_snapshot(&state) {
            Ok(snapshot) => {
                println!(
                    "LunaMobile Desktop (modo CLI/headless — compile no Windows ou com --features tauri-runtime para abrir o WebView2). Estado: {:?}, Encoder: {}, mTLS:{}, UDP:{}, LAN:{:?}, Tailscale:{:?}",
                    snapshot.vm_state,
                    snapshot.gpu_encoder,
                    snapshot.control_port,
                    snapshot.media_udp_port,
                    net.lan_ip,
                    net.tailscale_ip,
                );
            }
            Err(err) => {
                eprintln!("Falha ao obter estado do host LunaMobile: {err}");
                std::process::exit(1);
            }
        }
    }
}
