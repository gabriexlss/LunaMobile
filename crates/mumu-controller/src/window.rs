//! Isolamento Win32 da janela do emulador no Monitor Virtual `IddCx` diagonal.

use crate::{EmulatorError, VirtualDisplayPlacement};

/// Flags estendidas Win32 (`WS_EX_TOOLWINDOW` e `WS_EX_APPWINDOW`) para cálculo portável/testável.
pub const EXSTYLE_TOOLWINDOW: isize = 0x0000_0080;
pub const EXSTYLE_APPWINDOW: isize = 0x0004_0000;

/// Converte um handle hexadecimal (ex.: `"00840F4E"` ou `"0x00840F4E"`) em `usize`.
pub fn parse_hwnd_hex(raw: &str) -> Option<usize> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    usize::from_str_radix(hex, 16).ok().filter(|&h| h != 0)
}

/// Remove `WS_EX_APPWINDOW` e aplica `WS_EX_TOOLWINDOW` para ocultar a janela da barra de tarefas.
pub fn compute_toolwindow_exstyle(current_exstyle: isize) -> isize {
    (current_exstyle | EXSTYLE_TOOLWINDOW) & !EXSTYLE_APPWINDOW
}

/// Oculta `main_wnd` da barra de tarefas (`WS_EX_TOOLWINDOW`) e move para a posição diagonal
/// do Monitor Virtual `IddCx` sem roubar foco (`SWP_NOACTIVATE | SWP_NOZORDER`).
#[cfg(target_os = "windows")]
pub fn isolate_window_on_virtual_display(
    main_wnd: usize,
    placement: VirtualDisplayPlacement,
) -> Result<(), EmulatorError> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOZORDER, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };

    if main_wnd == 0 {
        return Err(EmulatorError::CommandFailed(
            "handle main_wnd inválido (0)".into(),
        ));
    }

    let hwnd = main_wnd as HWND;
    // SAFETY: `main_wnd` é um HWND fornecido pelo MuMuManager para a janela principal da instância.
    // `SetWindowLongPtrW` e `SetWindowPos` são seguros para handles inválidos (retornam 0).
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let updated = (current | WS_EX_TOOLWINDOW as isize) & !(WS_EX_APPWINDOW as isize);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated);

        let moved = SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            placement.pos_x,
            placement.pos_y,
            placement.width as i32,
            placement.height as i32,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        if moved == 0 {
            return Err(EmulatorError::CommandFailed(format!(
                "SetWindowPos falhou para HWND 0x{main_wnd:X}"
            )));
        }
    }

    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub fn isolate_window_on_virtual_display(
    main_wnd: usize,
    _placement: VirtualDisplayPlacement,
) -> Result<(), EmulatorError> {
    if main_wnd == 0 {
        return Err(EmulatorError::CommandFailed(
            "handle main_wnd inválido (0)".into(),
        ));
    }
    Err(EmulatorError::CommandFailed(
        "isolamento Win32 de janela disponível apenas no Windows".into(),
    ))
}
