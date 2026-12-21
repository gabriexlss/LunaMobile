//! Ponte ADB Loopback + `scrcpy-server` v5.1 em Modo Somente-Controle (`crates/adb-touch`).
//!
//! Traduz `TouchBatchPacket` do LunaMobile em mensagens binárias `INJECT_TOUCH_EVENT` (32 bytes)
//! do `scrcpy-server` v5.1, injetando até 10 dedos simultâneos diretamente no `InputManager` do
//! Android convidado sem mover o cursor do Windows nem roubar foco da janela ativa.

use bytes::{BufMut, Bytes, BytesMut};
use luna_protocol::{TouchAction, TouchBatchPacket, TouchPointer, MAX_TOUCH_POINTERS};
use std::net::{IpAddr, Ipv4Addr};
use thiserror::Error;

pub const SCRCPY_MSG_TYPE_INJECT_KEYCODE: u8 = 0;
pub const SCRCPY_MSG_TYPE_INJECT_TOUCH_EVENT: u8 = 2;
pub const SCRCPY_INJECT_TOUCH_MSG_LEN: usize = 32;

// Constantes MotionEvent do Android AOSP usadas pelo scrcpy-server
const AMOTION_EVENT_ACTION_DOWN: u8 = 0;
const AMOTION_EVENT_ACTION_UP: u8 = 1;
const AMOTION_EVENT_ACTION_MOVE: u8 = 2;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AdbTouchError {
    #[error("segurança ADB violada: endereço '{0}' não é loopback (127.0.0.1)")]
    NonLoopbackAdbForbidden(IpAddr),
    #[error("falha no canal de controle scrcpy-server: {0}")]
    ControlSocketError(String),
}

/// Garante por contrato que o ADB nunca se conecte a um IP externo fora de `127.0.0.1`.
pub fn validate_strict_loopback(ip: IpAddr) -> Result<(), AdbTouchError> {
    if ip == IpAddr::V4(Ipv4Addr::LOCALHOST) {
        Ok(())
    } else {
        Err(AdbTouchError::NonLoopbackAdbForbidden(ip))
    }
}

/// Serializa um único evento `INJECT_TOUCH_EVENT` (32 bytes exatos) compatível com `scrcpy-server` v4/v5:
/// `[type: u8][action: u8][pointer_id: i64][x: i32][y: i32][screen_w: u16][screen_h: u16][pressure: u16][action_btn: i32][buttons: i32]`
#[allow(clippy::too_many_arguments)]
pub fn serialize_scrcpy_touch_event(
    android_action: u8,
    pointer_id: u8,
    x: u16,
    y: u16,
    screen_width: u16,
    screen_height: u16,
    pressure_u16: u16,
    dst: &mut BytesMut,
) {
    dst.put_u8(SCRCPY_MSG_TYPE_INJECT_TOUCH_EVENT);
    dst.put_u8(android_action);
    dst.put_i64(pointer_id as i64);
    dst.put_i32(x as i32);
    dst.put_i32(y as i32);
    dst.put_u16(screen_width);
    dst.put_u16(screen_height);
    dst.put_u16(if android_action == AMOTION_EVENT_ACTION_UP {
        0
    } else {
        pressure_u16
    });
    dst.put_i32(0); // action_button (0 para toque capacitivo direto)
    dst.put_i32(0); // buttons
}

/// Rastreador com estado dos 10 dedos que reconcilia perdas de pacotes UDP via `active_pointers_bitmask`.
#[derive(Debug)]
pub struct MultiTouchReconciler {
    active_mask: u16,
    last_positions: [(u16, u16); MAX_TOUCH_POINTERS],
    screen_width: u16,
    screen_height: u16,
}

impl MultiTouchReconciler {
    pub fn new(screen_width: u16, screen_height: u16) -> Self {
        Self {
            active_mask: 0,
            last_positions: [(0, 0); MAX_TOUCH_POINTERS],
            screen_width,
            screen_height,
        }
    }

    pub fn update_screen_size(&mut self, width: u16, height: u16) {
        self.screen_width = width;
        self.screen_height = height;
    }

    /// Converte um `TouchBatchPacket` em 1..N mensagens `scrcpy-server` de 32 bytes,
    /// liberando automaticamente qualquer dedo cujo `ACTION_UP` tenha se perdido na rede.
    pub fn translate_batch(&mut self, batch: &TouchBatchPacket) -> Bytes {
        let mut out =
            BytesMut::with_capacity(SCRCPY_INJECT_TOUCH_MSG_LEN * (batch.pointers.len() + 2));

        // 1. Primeiro libera ponteiros órfãos detectados pela diferença na bitmask
        for orphan_id in TouchBatchPacket::find_orphaned_pointers(
            self.active_mask,
            batch.active_pointers_bitmask,
        ) {
            if (batch.action == TouchAction::Up || batch.action == TouchAction::PointerUp)
                && orphan_id == batch.action_pointer_id
            {
                continue; // será tratado explicitamente abaixo com a coordenada final exata
            }
            let (lx, ly) = self.last_positions[orphan_id as usize];
            serialize_scrcpy_touch_event(
                AMOTION_EVENT_ACTION_UP,
                orphan_id,
                lx,
                ly,
                self.screen_width,
                self.screen_height,
                0,
                &mut out,
            );
            self.active_mask &= !(1u16 << orphan_id);
        }

        // 2. Emite os eventos reais do lote
        match batch.action {
            TouchAction::Cancel => {
                for id in 0..(MAX_TOUCH_POINTERS as u8) {
                    if (self.active_mask & (1u16 << id)) != 0 {
                        let (lx, ly) = self.last_positions[id as usize];
                        serialize_scrcpy_touch_event(
                            AMOTION_EVENT_ACTION_UP,
                            id,
                            lx,
                            ly,
                            self.screen_width,
                            self.screen_height,
                            0,
                            &mut out,
                        );
                    }
                }
                self.active_mask = 0;
            }
            TouchAction::Down | TouchAction::PointerDown => {
                if let Some(p) = Self::find_pointer(&batch.pointers, batch.action_pointer_id) {
                    self.record_and_emit(AMOTION_EVENT_ACTION_DOWN, p, &mut out);
                    self.active_mask |= 1u16 << p.pointer_id;
                }
            }
            TouchAction::Up | TouchAction::PointerUp => {
                if let Some(p) = Self::find_pointer(&batch.pointers, batch.action_pointer_id) {
                    self.record_and_emit(AMOTION_EVENT_ACTION_UP, p, &mut out);
                    self.active_mask &= !(1u16 << p.pointer_id);
                }
            }
            TouchAction::Move => {
                for p in &batch.pointers {
                    if (p.pointer_id as usize) < MAX_TOUCH_POINTERS {
                        let bit = 1u16 << p.pointer_id;
                        // Se o pacote DOWN também se perdeu antes do MOVE, sintetiza DOWN primeiro!
                        let action = if (self.active_mask & bit) == 0 {
                            self.active_mask |= bit;
                            AMOTION_EVENT_ACTION_DOWN
                        } else {
                            AMOTION_EVENT_ACTION_MOVE
                        };
                        self.record_and_emit(action, p, &mut out);
                    }
                }
            }
        }

        out.freeze()
    }

    fn find_pointer(pointers: &[TouchPointer], id: u8) -> Option<&TouchPointer> {
        pointers.iter().find(|p| p.pointer_id == id)
    }

    fn record_and_emit(&mut self, action: u8, p: &TouchPointer, out: &mut BytesMut) {
        if (p.pointer_id as usize) < MAX_TOUCH_POINTERS {
            self.last_positions[p.pointer_id as usize] = (p.x, p.y);
            serialize_scrcpy_touch_event(
                action,
                p.pointer_id,
                p.x,
                p.y,
                self.screen_width,
                self.screen_height,
                p.pressure_u16,
                out,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_strict_loopback_adb_security() {
        assert!(validate_strict_loopback(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))).is_ok());
        assert!(validate_strict_loopback(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))).is_err());
        assert!(validate_strict_loopback(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))).is_err());
    }

    #[test]
    fn reconciler_emits_32_byte_scrcpy_frames_and_unsticks_dropped_up() {
        let mut rec = MultiTouchReconciler::new(2340, 1080);

        // Dedo 0 e Dedo 1 tocam a tela
        let down0 = TouchBatchPacket {
            batch_seq: 1,
            action: TouchAction::Down,
            action_pointer_id: 0,
            active_pointers_bitmask: 0b01,
            pointers: vec![TouchPointer {
                pointer_id: 0,
                tool_type: 1,
                x: 200,
                y: 800,
                pressure_u16: 65535,
            }],
        };
        assert_eq!(rec.translate_batch(&down0).len(), 32);

        let down1 = TouchBatchPacket {
            batch_seq: 2,
            action: TouchAction::PointerDown,
            action_pointer_id: 1,
            active_pointers_bitmask: 0b11,
            pointers: vec![TouchPointer {
                pointer_id: 1,
                tool_type: 1,
                x: 1900,
                y: 700,
                pressure_u16: 65535,
            }],
        };
        assert_eq!(rec.translate_batch(&down1).len(), 32);

        // Pacote PointerUp do dedo 1 se perdeu no Wi-Fi! Próximo Move vem só com dedo 0 (bitmask = 0b01):
        let move0 = TouchBatchPacket {
            batch_seq: 4,
            action: TouchAction::Move,
            action_pointer_id: 0,
            active_pointers_bitmask: 0b01,
            pointers: vec![TouchPointer {
                pointer_id: 0,
                tool_type: 1,
                x: 220,
                y: 810,
                pressure_u16: 65535,
            }],
        };
        let bytes = rec.translate_batch(&move0);
        // Deve ter emitido 2 mensagens de 32B: 1 UP sintético p/ dedo 1 + 1 MOVE p/ dedo 0!
        assert_eq!(bytes.len(), 64);
        assert_eq!(bytes[1], AMOTION_EVENT_ACTION_UP);
        assert_eq!(bytes[32 + 1], AMOTION_EVENT_ACTION_MOVE);
    }
}
