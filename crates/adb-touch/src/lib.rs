//! Ponte ADB Loopback + `scrcpy-server` v5.1 em Modo Somente-Controle (`crates/adb-touch`).
//!
//! Traduz `TouchBatchPacket` do LunaMobile em mensagens binárias `INJECT_TOUCH_EVENT` (32 bytes)
//! e comandos de navegação Android em mensagens `INJECT_KEYCODE` (14 bytes) do `scrcpy-server` v5.1,
//! injetando até 10 dedos simultâneos diretamente no `InputManager` do Android convidado sem mover
//! o cursor do Windows nem roubar foco da janela ativa.

pub mod bridge;

use bytes::{BufMut, Bytes, BytesMut};
use luna_protocol::{TouchAction, TouchBatchPacket, TouchPointer, MAX_TOUCH_POINTERS};
use std::net::{IpAddr, Ipv4Addr};
use thiserror::Error;

pub use bridge::{
    build_scrcpy_shell_command, format_scid_hex, generate_scid, ScrcpyControlBridge,
    ScrcpyControlConfig, DEFAULT_MUMU_ADB_PORT, SCRCPY_DEVICE_JAR_PATH,
    SCRCPY_DEVICE_NAME_META_LEN, SCRCPY_SERVER_VERSION,
};

pub const SCRCPY_MSG_TYPE_INJECT_KEYCODE: u8 = 0;
pub const SCRCPY_MSG_TYPE_INJECT_TOUCH_EVENT: u8 = 2;
pub const SCRCPY_INJECT_KEYCODE_MSG_LEN: usize = 14;
pub const SCRCPY_INJECT_TOUCH_MSG_LEN: usize = 32;

// Constantes MotionEvent do Android AOSP usadas pelo scrcpy-server
pub const AMOTION_EVENT_ACTION_DOWN: u8 = 0;
pub const AMOTION_EVENT_ACTION_UP: u8 = 1;
pub const AMOTION_EVENT_ACTION_MOVE: u8 = 2;

// Constantes KeyEvent do Android AOSP usadas pelo scrcpy-server
pub const AKEY_EVENT_ACTION_DOWN: u8 = 0;
pub const AKEY_EVENT_ACTION_UP: u8 = 1;
pub const AKEYCODE_HOME: u16 = 3;
pub const AKEYCODE_BACK: u16 = 4;
pub const AKEYCODE_VOLUME_UP: u16 = 24;
pub const AKEYCODE_VOLUME_DOWN: u16 = 25;
pub const AKEYCODE_APP_SWITCH: u16 = 187;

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

/// Serializa uma mensagem `SC_CONTROL_MSG_TYPE_INJECT_KEYCODE` (14 bytes exatos) compatível com `scrcpy-server` v4/v5:
/// `[type: u8][action: u8][keycode: i32][repeat: i32][metastate: i32]`
pub fn serialize_scrcpy_keycode_event(
    android_action: u8,
    keycode: u16,
    repeat: i32,
    metastate: i32,
    dst: &mut BytesMut,
) {
    dst.put_u8(SCRCPY_MSG_TYPE_INJECT_KEYCODE);
    dst.put_u8(android_action);
    dst.put_i32(keycode as i32);
    dst.put_i32(repeat);
    dst.put_i32(metastate);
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

    pub fn active_mask(&self) -> u16 {
        self.active_mask
    }

    pub fn screen_size(&self) -> (u16, u16) {
        (self.screen_width, self.screen_height)
    }

    /// Libera todos os dedos atualmente ativos emitindo `ACTION_UP` sintéticos nas últimas coordenadas conhecidas.
    pub fn release_all(&mut self) -> Bytes {
        let mut out = BytesMut::with_capacity(SCRCPY_INJECT_TOUCH_MSG_LEN * MAX_TOUCH_POINTERS);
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
        out.freeze()
    }

    /// Converte um `TouchBatchPacket` em 1..N mensagens `scrcpy-server` de 32 bytes,
    /// liberando automaticamente qualquer dedo cujo `ACTION_UP` tenha se perdido na rede.
    pub fn translate_batch(&mut self, batch: &TouchBatchPacket) -> Bytes {
        let mut out =
            BytesMut::with_capacity(SCRCPY_INJECT_TOUCH_MSG_LEN * (batch.pointers.len() + 2));

        let has_explicit_up_pointer =
            matches!(batch.action, TouchAction::Up | TouchAction::PointerUp)
                && Self::find_pointer(&batch.pointers, batch.action_pointer_id).is_some();

        // 1. Primeiro libera ponteiros órfãos detectados pela diferença na bitmask
        for orphan_id in TouchBatchPacket::find_orphaned_pointers(
            self.active_mask,
            batch.active_pointers_bitmask,
        ) {
            if has_explicit_up_pointer && orphan_id == batch.action_pointer_id {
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
                out.extend_from_slice(&self.release_all());
            }
            TouchAction::Down | TouchAction::PointerDown => {
                if let Some(p) = Self::find_pointer(&batch.pointers, batch.action_pointer_id) {
                    if (p.pointer_id as usize) < MAX_TOUCH_POINTERS {
                        self.record_and_emit(AMOTION_EVENT_ACTION_DOWN, p, &mut out);
                        self.active_mask |= 1u16 << p.pointer_id;
                    }
                }
            }
            TouchAction::Up | TouchAction::PointerUp => {
                if let Some(p) = Self::find_pointer(&batch.pointers, batch.action_pointer_id) {
                    if (p.pointer_id as usize) < MAX_TOUCH_POINTERS {
                        self.record_and_emit(AMOTION_EVENT_ACTION_UP, p, &mut out);
                        self.active_mask &= !(1u16 << p.pointer_id);
                    }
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
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn parse_touch_msg(chunk: &[u8]) -> (u8, u8, i64, i32, i32, u16, u16, u16) {
        assert_eq!(chunk.len(), SCRCPY_INJECT_TOUCH_MSG_LEN);
        (
            chunk[0],
            chunk[1],
            i64::from_be_bytes(chunk[2..10].try_into().unwrap()),
            i32::from_be_bytes(chunk[10..14].try_into().unwrap()),
            i32::from_be_bytes(chunk[14..18].try_into().unwrap()),
            u16::from_be_bytes(chunk[18..20].try_into().unwrap()),
            u16::from_be_bytes(chunk[20..22].try_into().unwrap()),
            u16::from_be_bytes(chunk[22..24].try_into().unwrap()),
        )
    }

    fn parse_keycode_msg(chunk: &[u8]) -> (u8, u8, i32, i32, i32) {
        assert_eq!(chunk.len(), SCRCPY_INJECT_KEYCODE_MSG_LEN);
        (
            chunk[0],
            chunk[1],
            i32::from_be_bytes(chunk[2..6].try_into().unwrap()),
            i32::from_be_bytes(chunk[6..10].try_into().unwrap()),
            i32::from_be_bytes(chunk[10..14].try_into().unwrap()),
        )
    }

    fn pointer(id: u8, x: u16, y: u16, pressure_u16: u16) -> TouchPointer {
        TouchPointer {
            pointer_id: id,
            tool_type: 1,
            x,
            y,
            pressure_u16,
        }
    }

    #[test]
    fn enforces_strict_loopback_adb_security() {
        assert!(validate_strict_loopback(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))).is_ok());
        assert!(validate_strict_loopback(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))).is_err());
        assert!(validate_strict_loopback(IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))).is_err());
        assert!(validate_strict_loopback("::1".parse().unwrap()).is_err());
    }

    #[test]
    fn builds_expected_scrcpy_v5_1_control_only_command() {
        let cmd = build_scrcpy_shell_command("0a1b2c3d");
        assert!(cmd.contains("CLASSPATH=/data/local/tmp/scrcpy-server.jar"));
        assert!(cmd.contains("com.genymobile.scrcpy.Server 5.1"));
        assert!(cmd.contains("scid=0a1b2c3d"));
        assert!(cmd.contains("video=false audio=false control=true cleanup=false"));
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
            pointers: vec![pointer(0, 200, 800, 65535)],
        };
        assert_eq!(rec.translate_batch(&down0).len(), 32);

        let down1 = TouchBatchPacket {
            batch_seq: 2,
            action: TouchAction::PointerDown,
            action_pointer_id: 1,
            active_pointers_bitmask: 0b11,
            pointers: vec![pointer(1, 1900, 700, 65535)],
        };
        assert_eq!(rec.translate_batch(&down1).len(), 32);

        // Pacote PointerUp do dedo 1 se perdeu no Wi-Fi! Próximo Move vem só com dedo 0 (bitmask = 0b01):
        let move0 = TouchBatchPacket {
            batch_seq: 4,
            action: TouchAction::Move,
            action_pointer_id: 0,
            active_pointers_bitmask: 0b01,
            pointers: vec![pointer(0, 220, 810, 65535)],
        };
        let bytes = rec.translate_batch(&move0);
        // Deve ter emitido 2 mensagens de 32B: 1 UP sintético p/ dedo 1 + 1 MOVE p/ dedo 0!
        assert_eq!(bytes.len(), 64);
        assert_eq!(bytes[1], AMOTION_EVENT_ACTION_UP);
        assert_eq!(bytes[32 + 1], AMOTION_EVENT_ACTION_MOVE);
    }

    #[test]
    fn keycode_serialization_produces_exact_14_byte_frame() {
        let mut buf = BytesMut::new();
        serialize_scrcpy_keycode_event(AKEY_EVENT_ACTION_DOWN, AKEYCODE_HOME, 0, 0, &mut buf);
        assert_eq!(buf.len(), SCRCPY_INJECT_KEYCODE_MSG_LEN);
        assert_eq!(
            parse_keycode_msg(&buf),
            (
                SCRCPY_MSG_TYPE_INJECT_KEYCODE,
                AKEY_EVENT_ACTION_DOWN,
                3,
                0,
                0
            )
        );
    }

    #[test]
    fn reconciler_ignores_out_of_range_pointer_ids_without_panicking() {
        let mut rec = MultiTouchReconciler::new(1920, 1080);
        let bad = TouchBatchPacket {
            batch_seq: 1,
            action: TouchAction::Down,
            action_pointer_id: 20,
            active_pointers_bitmask: 0,
            pointers: vec![pointer(20, 100, 100, 500)],
        };
        assert!(rec.translate_batch(&bad).is_empty());
        assert_eq!(rec.active_mask(), 0);
    }

    #[tokio::test]
    async fn bridge_rejects_non_loopback_target() {
        let mut cfg = ScrcpyControlConfig::new(
            DEFAULT_MUMU_ADB_PORT,
            PathBuf::from("scrcpy-server.jar"),
            2340,
            1080,
        );
        cfg.adb_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 5));
        let err = ScrcpyControlBridge::start(cfg).await.err().unwrap();
        assert!(matches!(err, AdbTouchError::NonLoopbackAdbForbidden(_)));

        let ok_cfg = ScrcpyControlConfig::new(
            DEFAULT_MUMU_ADB_PORT,
            PathBuf::from("scrcpy-server.jar"),
            2340,
            1080,
        );
        let bad_addr: std::net::SocketAddr = "10.0.0.2:27183".parse().unwrap();
        let err = ScrcpyControlBridge::connect_loopback(bad_addr, ok_cfg)
            .await
            .err()
            .unwrap();
        assert!(matches!(err, AdbTouchError::NonLoopbackAdbForbidden(_)));
    }

    #[tokio::test]
    async fn bridge_streams_three_finger_touch_orphan_recovery_and_nav_keys_to_mock_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            // Envia dummy byte do scrcpy-server + metadados de 64 bytes
            sock.write_u8(0x00).await.unwrap();
            let mut meta = [0u8; SCRCPY_DEVICE_NAME_META_LEN];
            let name = b"MuMuPlayer12";
            meta[..name.len()].copy_from_slice(name);
            sock.write_all(&meta).await.unwrap();
            sock.flush().await.unwrap();

            // 1) 3 DOWNs (3 * 32 = 96 bytes)
            // 2) 1 MOVE de 3 dedos (3 * 32 = 96 bytes)
            // 3) Reconciliação de dedo 1 órfão + MOVE dedos 0 e 2 (3 * 32 = 96 bytes)
            // 4) HOME (DOWN+UP = 28 bytes)
            // 5) BACK (DOWN+UP = 28 bytes)
            // 6) release_all na desconexão (2 * 32 = 64 bytes)
            let expected_len = 96 + 96 + 96 + 28 + 28 + 64;
            let mut received = vec![0u8; expected_len];
            sock.read_exact(&mut received).await.unwrap();
            received
        });

        let mut cfg = ScrcpyControlConfig::new(
            DEFAULT_MUMU_ADB_PORT,
            PathBuf::from("scrcpy-server.jar"),
            2340,
            1080,
        );
        cfg.read_device_name_meta = true;
        let mut bridge = ScrcpyControlBridge::connect_loopback(addr, cfg)
            .await
            .unwrap();
        assert_eq!(bridge.device_name(), Some("MuMuPlayer12"));

        // 3 dedos tocam a tela
        assert_eq!(
            bridge
                .inject_touch_batch(&TouchBatchPacket {
                    batch_seq: 1,
                    action: TouchAction::Down,
                    action_pointer_id: 0,
                    active_pointers_bitmask: 0b001,
                    pointers: vec![pointer(0, 200, 800, 65535)],
                })
                .await
                .unwrap(),
            32
        );
        assert_eq!(
            bridge
                .inject_touch_batch(&TouchBatchPacket {
                    batch_seq: 2,
                    action: TouchAction::PointerDown,
                    action_pointer_id: 1,
                    active_pointers_bitmask: 0b011,
                    pointers: vec![pointer(0, 200, 800, 65535), pointer(1, 1100, 500, 50000)],
                })
                .await
                .unwrap(),
            32
        );
        assert_eq!(
            bridge
                .inject_touch_batch(&TouchBatchPacket {
                    batch_seq: 3,
                    action: TouchAction::PointerDown,
                    action_pointer_id: 2,
                    active_pointers_bitmask: 0b111,
                    pointers: vec![
                        pointer(0, 200, 800, 65535),
                        pointer(1, 1100, 500, 50000),
                        pointer(2, 2100, 750, 42000),
                    ],
                })
                .await
                .unwrap(),
            32
        );
        assert_eq!(bridge.active_pointer_mask(), 0b111);

        // Movimento simultâneo de 3 dedos
        assert_eq!(
            bridge
                .inject_touch_batch(&TouchBatchPacket {
                    batch_seq: 4,
                    action: TouchAction::Move,
                    action_pointer_id: 0,
                    active_pointers_bitmask: 0b111,
                    pointers: vec![
                        pointer(0, 240, 820, 65535),
                        pointer(1, 1150, 540, 48000),
                        pointer(2, 2120, 760, 40000),
                    ],
                })
                .await
                .unwrap(),
            96
        );

        // Dedo 1 perdeu o PointerUp! Próximo lote traz só 0 e 2 (bitmask = 0b101)
        assert_eq!(
            bridge
                .inject_touch_batch(&TouchBatchPacket {
                    batch_seq: 6,
                    action: TouchAction::Move,
                    action_pointer_id: 0,
                    active_pointers_bitmask: 0b101,
                    pointers: vec![pointer(0, 260, 830, 65535), pointer(2, 2140, 770, 40000),],
                })
                .await
                .unwrap(),
            96
        );
        assert_eq!(bridge.active_pointer_mask(), 0b101);

        // Injeção de teclas HOME (3) e BACK (4)
        bridge.inject_android_keycode(AKEYCODE_HOME).await.unwrap();
        bridge.inject_android_keycode(AKEYCODE_BACK).await.unwrap();

        // Desligamento deve soltar dedos 0 e 2 restantes
        bridge.shutdown().await.unwrap();

        let raw = server_task.await.unwrap();
        let mut cursor = 0;

        // Valida os 3 DOWNs
        let m0 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            m0,
            (2, AMOTION_EVENT_ACTION_DOWN, 0, 200, 800, 2340, 1080, 65535)
        );
        let m1 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            m1,
            (
                2,
                AMOTION_EVENT_ACTION_DOWN,
                1,
                1100,
                500,
                2340,
                1080,
                50000
            )
        );
        let m2 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            m2,
            (
                2,
                AMOTION_EVENT_ACTION_DOWN,
                2,
                2100,
                750,
                2340,
                1080,
                42000
            )
        );

        // Valida 3 MOVEs
        let mv0 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            mv0,
            (2, AMOTION_EVENT_ACTION_MOVE, 0, 240, 820, 2340, 1080, 65535)
        );
        let mv1 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            mv1,
            (
                2,
                AMOTION_EVENT_ACTION_MOVE,
                1,
                1150,
                540,
                2340,
                1080,
                48000
            )
        );
        let mv2 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            mv2,
            (
                2,
                AMOTION_EVENT_ACTION_MOVE,
                2,
                2120,
                760,
                2340,
                1080,
                40000
            )
        );

        // Valida UP sintético do dedo 1 órfão (última posição 1150, 540, pressão 0) + MOVEs dos dedos 0 e 2
        let orphan_up = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            orphan_up,
            (2, AMOTION_EVENT_ACTION_UP, 1, 1150, 540, 2340, 1080, 0)
        );
        let mv0_b = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            mv0_b,
            (2, AMOTION_EVENT_ACTION_MOVE, 0, 260, 830, 2340, 1080, 65535)
        );
        let mv2_b = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            mv2_b,
            (
                2,
                AMOTION_EVENT_ACTION_MOVE,
                2,
                2140,
                770,
                2340,
                1080,
                40000
            )
        );

        // Valida HOME DOWN/UP
        assert_eq!(
            parse_keycode_msg(&raw[cursor..cursor + 14]),
            (0, AKEY_EVENT_ACTION_DOWN, AKEYCODE_HOME as i32, 0, 0)
        );
        cursor += 14;
        assert_eq!(
            parse_keycode_msg(&raw[cursor..cursor + 14]),
            (0, AKEY_EVENT_ACTION_UP, AKEYCODE_HOME as i32, 0, 0)
        );
        cursor += 14;

        // Valida BACK DOWN/UP
        assert_eq!(
            parse_keycode_msg(&raw[cursor..cursor + 14]),
            (0, AKEY_EVENT_ACTION_DOWN, AKEYCODE_BACK as i32, 0, 0)
        );
        cursor += 14;
        assert_eq!(
            parse_keycode_msg(&raw[cursor..cursor + 14]),
            (0, AKEY_EVENT_ACTION_UP, AKEYCODE_BACK as i32, 0, 0)
        );
        cursor += 14;

        // Valida liberação dos dedos 0 e 2 no shutdown
        let rel0 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            rel0,
            (2, AMOTION_EVENT_ACTION_UP, 0, 260, 830, 2340, 1080, 0)
        );
        let rel2 = parse_touch_msg(&raw[cursor..cursor + 32]);
        cursor += 32;
        assert_eq!(
            rel2,
            (2, AMOTION_EVENT_ACTION_UP, 2, 2140, 770, 2340, 1080, 0)
        );
        assert_eq!(cursor, raw.len());
    }

    #[tokio::test]
    async fn bridge_retries_when_forwarded_tunnel_closes_before_dummy_byte() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            // Primeira tentativa fecha imediatamente (simulando adb forward antes do app_process abrir)
            let (sock1, _) = listener.accept().await.unwrap();
            drop(sock1);

            // Segunda tentativa envia o dummy byte corretamente e recebe APP_SWITCH
            let (mut sock2, _) = listener.accept().await.unwrap();
            sock2.write_u8(0x00).await.unwrap();
            sock2.flush().await.unwrap();
            let mut key_bytes = [0u8; SCRCPY_INJECT_KEYCODE_MSG_LEN * 2];
            sock2.read_exact(&mut key_bytes).await.unwrap();
            key_bytes
        });

        let mut cfg = ScrcpyControlConfig::new(
            DEFAULT_MUMU_ADB_PORT,
            PathBuf::from("scrcpy-server.jar"),
            1920,
            1080,
        );
        cfg.connect_retries = 5;
        cfg.connect_retry_delay = Duration::from_millis(20);

        let mut bridge = ScrcpyControlBridge::connect_loopback(addr, cfg)
            .await
            .unwrap();
        bridge
            .inject_android_keycode(AKEYCODE_APP_SWITCH)
            .await
            .unwrap();
        let key_bytes = server_task.await.unwrap();
        assert_eq!(
            parse_keycode_msg(&key_bytes[..14]),
            (0, AKEY_EVENT_ACTION_DOWN, AKEYCODE_APP_SWITCH as i32, 0, 0)
        );
        assert_eq!(
            parse_keycode_msg(&key_bytes[14..28]),
            (0, AKEY_EVENT_ACTION_UP, AKEYCODE_APP_SWITCH as i32, 0, 0)
        );
    }
}
