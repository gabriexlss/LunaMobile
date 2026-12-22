//! Async TCP control bridge managing the `scrcpy-server` v5.1 lifecycle over strict loopback ADB.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::BytesMut;
use luna_protocol::TouchBatchPacket;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use crate::{
    serialize_scrcpy_keycode_event, validate_strict_loopback, AdbTouchError, MultiTouchReconciler,
    AKEY_EVENT_ACTION_DOWN, AKEY_EVENT_ACTION_UP, SCRCPY_INJECT_KEYCODE_MSG_LEN,
};

pub const SCRCPY_SERVER_VERSION: &str = "5.1";
pub const SCRCPY_DEVICE_JAR_PATH: &str = "/data/local/tmp/scrcpy-server.jar";
pub const SCRCPY_DEVICE_NAME_META_LEN: usize = 64;
pub const DEFAULT_MUMU_ADB_PORT: u16 = 16384;

static SCID_COUNTER: AtomicU32 = AtomicU32::new(1);

/// Generates a 31-bit non-negative `scid` matching `scrcpy-server` requirements.
pub fn generate_scid() -> u32 {
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    hasher.write_u32(SCID_COUNTER.fetch_add(1, Ordering::Relaxed));
    (hasher.finish() as u32) & 0x7FFF_FFFF
}

/// Formats a `scid` as an 8-character lowercase hexadecimal string.
pub fn format_scid_hex(scid: u32) -> String {
    format!("{:08x}", scid & 0x7FFF_FFFF)
}

/// Builds the exact `adb shell` command launching `scrcpy-server` v5.1 in control-only mode.
pub fn build_scrcpy_shell_command(scid_hex: &str) -> String {
    format!(
        "CLASSPATH={SCRCPY_DEVICE_JAR_PATH} app_process / com.genymobile.scrcpy.Server \
         {SCRCPY_SERVER_VERSION} scid={scid_hex} log_level=info \
         video=false audio=false control=true cleanup=false"
    )
}

/// Configuration for [`ScrcpyControlBridge`].
#[derive(Debug, Clone)]
pub struct ScrcpyControlConfig {
    pub adb_exe_path: PathBuf,
    pub adb_ip: IpAddr,
    pub adb_port: u16,
    pub scrcpy_jar_path: PathBuf,
    /// Local port forwarded to `localabstract:scrcpy_<scid_hex>`. Use `0` to auto-assign via `adb forward tcp:0`.
    pub local_tunnel_port: u16,
    pub screen_width: u16,
    pub screen_height: u16,
    pub scid: u32,
    /// When `true`, also reads the 64-byte NUL-padded UTF-8 device name sent after the dummy byte.
    pub read_device_name_meta: bool,
    pub handshake_timeout: Duration,
    pub connect_retries: u32,
    pub connect_retry_delay: Duration,
}

impl ScrcpyControlConfig {
    pub fn new(
        adb_port: u16,
        scrcpy_jar_path: PathBuf,
        screen_width: u16,
        screen_height: u16,
    ) -> Self {
        let default_adb = if cfg!(target_os = "windows") {
            "adb.exe"
        } else {
            "adb"
        };
        Self {
            adb_exe_path: PathBuf::from(default_adb),
            adb_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            adb_port,
            scrcpy_jar_path,
            local_tunnel_port: 0,
            screen_width,
            screen_height,
            scid: generate_scid(),
            read_device_name_meta: false,
            handshake_timeout: Duration::from_secs(5),
            connect_retries: 25,
            connect_retry_delay: Duration::from_millis(100),
        }
    }

    pub fn adb_serial(&self) -> String {
        format!("{}:{}", self.adb_ip, self.adb_port)
    }

    pub fn scid_hex(&self) -> String {
        format_scid_hex(self.scid)
    }
}

/// Asynchronous control client for `scrcpy-server` v5.1 over a strict `127.0.0.1` TCP tunnel.
pub struct ScrcpyControlBridge {
    stream: TcpStream,
    reconciler: MultiTouchReconciler,
    tunnel_addr: SocketAddr,
    adb_exe_path: PathBuf,
    adb_serial: Option<String>,
    forwarded_port: Option<u16>,
    scid_hex: String,
    device_name: Option<String>,
    server_child: Option<Child>,
}

impl ScrcpyControlBridge {
    /// Launches `scrcpy-server` v5.1 via local `adb`, sets up port forwarding on `127.0.0.1`,
    /// connects with `TCP_NODELAY`, and validates the initial dummy byte handshake.
    pub async fn start(config: ScrcpyControlConfig) -> Result<Self, AdbTouchError> {
        validate_strict_loopback(config.adb_ip)?;
        if config.adb_port == 0 {
            return Err(AdbTouchError::ControlSocketError(
                "porta ADB inválida: 0".into(),
            ));
        }

        let serial = config.adb_serial();
        let scid_hex = config.scid_hex();

        run_adb_checked(&config.adb_exe_path, &["connect", &serial]).await?;

        let jar_str = config.scrcpy_jar_path.to_string_lossy().into_owned();
        run_adb_checked(
            &config.adb_exe_path,
            &["-s", &serial, "push", &jar_str, SCRCPY_DEVICE_JAR_PATH],
        )
        .await?;

        let forward_spec_local = format!("tcp:{}", config.local_tunnel_port);
        let forward_spec_remote = format!("localabstract:scrcpy_{scid_hex}");
        let forward_out = run_adb_checked(
            &config.adb_exe_path,
            &[
                "-s",
                &serial,
                "forward",
                &forward_spec_local,
                &forward_spec_remote,
            ],
        )
        .await?;

        let tunnel_port = if config.local_tunnel_port == 0 {
            parse_forwarded_port(&forward_out)?
        } else {
            config.local_tunnel_port
        };
        let tunnel_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), tunnel_port);

        let shell_cmd = build_scrcpy_shell_command(&scid_hex);
        let mut child = Command::new(&config.adb_exe_path)
            .args(["-s", &serial, "shell", &shell_cmd])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                AdbTouchError::ControlSocketError(format!(
                    "falha ao iniciar processo scrcpy-server via adb: {e}"
                ))
            })?;

        match connect_and_handshake_with_retries(tunnel_addr, &config).await {
            Ok((stream, device_name)) => Ok(Self {
                stream,
                reconciler: MultiTouchReconciler::new(config.screen_width, config.screen_height),
                tunnel_addr,
                adb_exe_path: config.adb_exe_path,
                adb_serial: Some(serial),
                forwarded_port: Some(tunnel_port),
                scid_hex,
                device_name,
                server_child: Some(child),
            }),
            Err(err) => {
                let _ = child.kill().await;
                let _ = remove_adb_forward(&config.adb_exe_path, &serial, tunnel_port).await;
                Err(err)
            }
        }
    }

    /// Connects directly to an already-forwarded (or mocked) loopback `scrcpy-server` socket.
    pub async fn connect_loopback(
        tunnel_addr: SocketAddr,
        config: ScrcpyControlConfig,
    ) -> Result<Self, AdbTouchError> {
        validate_strict_loopback(config.adb_ip)?;
        validate_strict_loopback(tunnel_addr.ip())?;

        let (stream, device_name) =
            connect_and_handshake_with_retries(tunnel_addr, &config).await?;
        let scid_hex = config.scid_hex();
        Ok(Self {
            stream,
            reconciler: MultiTouchReconciler::new(config.screen_width, config.screen_height),
            tunnel_addr,
            adb_exe_path: config.adb_exe_path,
            adb_serial: None,
            forwarded_port: None,
            scid_hex,
            device_name,
            server_child: None,
        })
    }

    /// Translates and injects a multi-touch batch through [`MultiTouchReconciler`].
    /// Returns the number of bytes written to the control socket (a multiple of 32).
    pub async fn inject_touch_batch(
        &mut self,
        batch: &TouchBatchPacket,
    ) -> Result<usize, AdbTouchError> {
        let payload = self.reconciler.translate_batch(batch);
        if payload.is_empty() {
            return Ok(0);
        }
        self.write_and_flush(&payload).await?;
        Ok(payload.len())
    }

    /// Injects a single `SC_CONTROL_MSG_TYPE_INJECT_KEYCODE` (14-byte) event (`DOWN` or `UP`).
    pub async fn inject_keycode_action(
        &mut self,
        action: u8,
        keycode: u16,
    ) -> Result<(), AdbTouchError> {
        let mut buf = BytesMut::with_capacity(SCRCPY_INJECT_KEYCODE_MSG_LEN);
        serialize_scrcpy_keycode_event(action, keycode, 0, 0, &mut buf);
        self.write_and_flush(&buf).await
    }

    /// Injects a full Android key tap (`ACTION_DOWN` followed immediately by `ACTION_UP`),
    /// packed into one contiguous 28-byte write for sub-millisecond latency.
    pub async fn inject_android_keycode(&mut self, keycode: u16) -> Result<(), AdbTouchError> {
        let mut buf = BytesMut::with_capacity(SCRCPY_INJECT_KEYCODE_MSG_LEN * 2);
        serialize_scrcpy_keycode_event(AKEY_EVENT_ACTION_DOWN, keycode, 0, 0, &mut buf);
        serialize_scrcpy_keycode_event(AKEY_EVENT_ACTION_UP, keycode, 0, 0, &mut buf);
        self.write_and_flush(&buf).await
    }

    /// Releases any currently active fingers by emitting synthetic `ACTION_UP` frames.
    pub async fn release_all_touches(&mut self) -> Result<usize, AdbTouchError> {
        let payload = self.reconciler.release_all();
        if payload.is_empty() {
            return Ok(0);
        }
        self.write_and_flush(&payload).await?;
        Ok(payload.len())
    }

    pub fn update_screen_size(&mut self, width: u16, height: u16) {
        self.reconciler.update_screen_size(width, height);
    }

    pub fn device_name(&self) -> Option<&str> {
        self.device_name.as_deref()
    }

    pub fn tunnel_addr(&self) -> SocketAddr {
        self.tunnel_addr
    }

    pub fn active_pointer_mask(&self) -> u16 {
        self.reconciler.active_mask()
    }

    pub fn scid_hex(&self) -> &str {
        &self.scid_hex
    }

    /// Cleanly releases active touches, closes the control socket, stops the spawned
    /// `scrcpy-server` child process, and removes any created `adb forward` rule.
    pub async fn shutdown(&mut self) -> Result<(), AdbTouchError> {
        let _ = self.release_all_touches().await;
        let _ = self.stream.shutdown().await;
        if let Some(mut child) = self.server_child.take() {
            let _ = child.kill().await;
        }
        if let (Some(serial), Some(port)) = (self.adb_serial.take(), self.forwarded_port.take()) {
            let _ = remove_adb_forward(&self.adb_exe_path, &serial, port).await;
        }
        Ok(())
    }

    async fn write_and_flush(&mut self, bytes: &[u8]) -> Result<(), AdbTouchError> {
        self.stream.write_all(bytes).await.map_err(|e| {
            AdbTouchError::ControlSocketError(format!("falha ao enviar comando scrcpy: {e}"))
        })?;
        self.stream.flush().await.map_err(|e| {
            AdbTouchError::ControlSocketError(format!("falha ao dar flush no socket scrcpy: {e}"))
        })
    }
}

async fn connect_and_handshake_with_retries(
    tunnel_addr: SocketAddr,
    config: &ScrcpyControlConfig,
) -> Result<(TcpStream, Option<String>), AdbTouchError> {
    let attempts = config.connect_retries.max(1);
    let mut last_err = String::new();

    for attempt in 0..attempts {
        match try_connect_and_handshake(tunnel_addr, config).await {
            Ok(ready) => return Ok(ready),
            Err(err) => {
                last_err = err.to_string();
                if attempt + 1 < attempts {
                    sleep(config.connect_retry_delay).await;
                }
            }
        }
    }

    Err(AdbTouchError::ControlSocketError(format!(
        "não foi possível completar handshake scrcpy-server em {tunnel_addr} após {attempts} tentativas: {last_err}"
    )))
}

async fn try_connect_and_handshake(
    tunnel_addr: SocketAddr,
    config: &ScrcpyControlConfig,
) -> Result<(TcpStream, Option<String>), AdbTouchError> {
    let mut stream = timeout(config.handshake_timeout, TcpStream::connect(tunnel_addr))
        .await
        .map_err(|_| AdbTouchError::ControlSocketError("timeout ao conectar ao túnel TCP".into()))?
        .map_err(|e| AdbTouchError::ControlSocketError(format!("erro de conexão TCP: {e}")))?;

    stream.set_nodelay(true).map_err(|e| {
        AdbTouchError::ControlSocketError(format!("falha ao ativar TCP_NODELAY: {e}"))
    })?;

    // scrcpy-server writes a 1-byte dummy byte (0x00) on the forwarded tunnel once ready.
    let mut dummy = [0u8; 1];
    timeout(config.handshake_timeout, stream.read_exact(&mut dummy))
        .await
        .map_err(|_| AdbTouchError::ControlSocketError("timeout lendo dummy byte".into()))?
        .map_err(|e| AdbTouchError::ControlSocketError(format!("erro lendo dummy byte: {e}")))?;

    let device_name = if config.read_device_name_meta {
        let mut meta = [0u8; SCRCPY_DEVICE_NAME_META_LEN];
        timeout(config.handshake_timeout, stream.read_exact(&mut meta))
            .await
            .map_err(|_| {
                AdbTouchError::ControlSocketError("timeout lendo metadados do dispositivo".into())
            })?
            .map_err(|e| {
                AdbTouchError::ControlSocketError(format!(
                    "erro lendo metadados do dispositivo: {e}"
                ))
            })?;
        let end = meta.iter().position(|&b| b == 0).unwrap_or(meta.len());
        let name = String::from_utf8_lossy(&meta[..end]).trim().to_string();
        if name.is_empty() {
            None
        } else {
            Some(name)
        }
    } else {
        None
    };

    Ok((stream, device_name))
}

async fn run_adb_checked(adb_exe: &PathBuf, args: &[&str]) -> Result<String, AdbTouchError> {
    let output = Command::new(adb_exe)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| {
            AdbTouchError::ControlSocketError(format!(
                "falha ao executar '{}' {:?}: {e}",
                adb_exe.display(),
                args
            ))
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() {
        return Err(AdbTouchError::ControlSocketError(format!(
            "adb {:?} falhou (exit {:?}): stdout='{stdout}' stderr='{stderr}'",
            args,
            output.status.code()
        )));
    }
    Ok(stdout)
}

async fn remove_adb_forward(
    adb_exe: &PathBuf,
    serial: &str,
    local_port: u16,
) -> Result<(), AdbTouchError> {
    let spec = format!("tcp:{local_port}");
    let _ = run_adb_checked(adb_exe, &["-s", serial, "forward", "--remove", &spec]).await?;
    Ok(())
}

fn parse_forwarded_port(adb_stdout: &str) -> Result<u16, AdbTouchError> {
    adb_stdout
        .lines()
        .find_map(|line| line.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .ok_or_else(|| {
            AdbTouchError::ControlSocketError(format!(
                "não foi possível extrair porta local do 'adb forward tcp:0': '{adb_stdout}'"
            ))
        })
}
