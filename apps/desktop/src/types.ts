export type VmRuntimeState =
  | "stopped"
  | "starting"
  | "running_virtual_display"
  | "streaming"
  | "grace_hold";

export type DependencyId =
  | "idd_cx_virtual_display"
  | "mu_mu_player12"
  | "scrcpy_server"
  | "gpu_hardware_encoder"
  | "cpu_virtualization"
  | "windows_firewall"
  | "tailscale_vpn";

export type CheckStatus =
  | "ready"
  | "action_required"
  | "installing"
  | "optional_missing";

export interface DependencyStatusItem {
  id: DependencyId;
  display_name: string;
  mandatory: boolean;
  status: CheckStatus;
  detected_version: string | null;
  detail_message: string;
  can_auto_install: boolean;
  download_url: string | null;
  expected_sha256: string | null;
}

export interface PreflightReport {
  all_mandatory_ready: boolean;
  items: DependencyStatusItem[];
}

export interface VmHardwareProfile {
  vm_index: number;
  cpu_cores: number;
  memory_mb: number;
  width: number;
  height: number;
  dpi: number;
  max_fps: number;
  prefer_vulkan: boolean;
}

export interface UpdateVmSettingsInput {
  profile: VmHardwareProfile;
  auto_stop_after_disconnect_mins: number;
  mute_host_audio_on_stream: boolean;
}

export interface PairedDeviceRecord {
  device_id: string;
  device_name: string;
  cert_fingerprint_sha256: string;
  last_resolution: string;
}

export interface HostDashboardSnapshot {
  vm_state: VmRuntimeState;
  gpu_encoder: string;
  control_port: number;
  media_udp_port: number;
  active_client: string | null;
  profile: VmHardwareProfile;
  auto_stop_after_disconnect_mins: number;
  mute_host_audio_on_stream: boolean;
  paired_devices: PairedDeviceRecord[];
}

export interface PairingChallenge {
  pin_code: string;
  qr_payload_json: string;
  expires_in_secs: number;
}

export interface InstalledAndroidApp {
  package_name: string;
  app_name: string;
  version: string;
}

export type NavTabId =
  | "dashboard"
  | "environment"
  | "settings"
  | "apps"
  | "pairing";

export interface NetworkAddresses {
  lan_ip: string | null;
  tailscale_ip: string | null;
  all_ipv4: string[];
}

export interface ProvisionProgress {
  current: number;
  total: number;
  activeName: string;
}

export interface ActivityLogEntry {
  id: string;
  timestamp: string;
  level: "info" | "ok" | "warn" | "error";
  message: string;
}
