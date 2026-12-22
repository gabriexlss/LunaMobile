import { invoke } from "@tauri-apps/api/core";
import type {
  DependencyId,
  DependencyStatusItem,
  HostDashboardSnapshot,
  InstalledAndroidApp,
  NetworkAddresses,
  PairingChallenge,
  PreflightReport,
  UpdateVmSettingsInput,
} from "./types";

/** Detecta se o frontend está rodando dentro do runtime WebView2 do Tauri v2. */
export function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    "__TAURI_INTERNALS__" in window
  );
}

// Estado em memória para modo preview/navegador fora do WebView2.
let mockSnapshot: HostDashboardSnapshot = {
  vm_state: "stopped",
  gpu_encoder: "NVIDIA NVENC (D3D11)",
  control_port: 47984,
  media_udp_port: 47998,
  active_client: null,
  profile: {
    vm_index: 0,
    cpu_cores: 4,
    memory_mb: 4096,
    width: 2340,
    height: 1080,
    dpi: 420,
    max_fps: 120,
    prefer_vulkan: true,
  },
  auto_stop_after_disconnect_mins: 10,
  mute_host_audio_on_stream: true,
  paired_devices: [
    {
      device_id: "mock-pixel-9",
      device_name: "Pixel 9 Pro (Simulado)",
      cert_fingerprint_sha256: "9F:3A:7C:12:4E:81:B0:5D:C2:6A:19:F4:08:7E:31:AA",
      last_resolution: "2340×1080 @ 120 Hz",
    },
  ],
};

let mockDependencies: DependencyStatusItem[] = [
  {
    id: "idd_cx_virtual_display",
    display_name: "Driver de Monitor Virtual (IddCx)",
    mandatory: true,
    status: "action_required",
    detected_version: null,
    detail_message:
      "Obrigatório para rodar o Android 100% invisível em 2º plano sem queda de FPS.",
    can_auto_install: true,
    download_url:
      "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest",
    expected_sha256: null,
  },
  {
    id: "mu_mu_player12",
    display_name: "Motor Android (MuMu Player 12 + MuMuManager)",
    mandatory: true,
    status: "ready",
    detected_version: "MuMu 12 (CLI pronta)",
    detail_message:
      "MuMuManager.exe localizado; pronto para controle silencioso sem abrir UI externa.",
    can_auto_install: true,
    download_url: "https://www.mumuplayer.com/",
    expected_sha256: null,
  },
  {
    id: "scrcpy_server",
    display_name: "Ponte Multi-Touch (scrcpy-server v5.1)",
    mandatory: true,
    status: "action_required",
    detected_version: null,
    detail_message:
      "Será baixado automaticamente para a pasta local do LunaMobile com validação SHA-256.",
    can_auto_install: true,
    download_url: "https://github.com/Genymobile/scrcpy/releases/tag/v5.1",
    expected_sha256:
      "sha256: aguardando manifesto verificado da release v5.1",
  },
  {
    id: "gpu_hardware_encoder",
    display_name: "GPU Direct3D 11 & Hardware Video Encoder",
    mandatory: true,
    status: "ready",
    detected_version: "Auto-Detect (NVENC / AMD MF / Intel QSV)",
    detail_message:
      "Compatível com NVIDIA NVENC, AMD Radeon VCN (Media Foundation HW) e Intel QuickSync.",
    can_auto_install: false,
    download_url: null,
    expected_sha256: null,
  },
  {
    id: "windows_firewall",
    display_name: "Regra de Firewall Local (LAN + Tailscale)",
    mandatory: true,
    status: "ready",
    detected_version: "Portas 47984/TCP · 47998/UDP",
    detail_message:
      "Portas mTLS/UDP liberadas apenas na LAN e 100.64.0.0/10; ADB bloqueado externamente.",
    can_auto_install: true,
    download_url: null,
    expected_sha256: null,
  },
  {
    id: "tailscale_vpn",
    display_name: "Tailscale VPN (Acesso Remoto 4G/5G)",
    mandatory: false,
    status: "optional_missing",
    detected_version: null,
    detail_message:
      "Opcional: necessário apenas para jogar fora da rede Wi-Fi de casa.",
    can_auto_install: true,
    download_url: "https://tailscale.com/download/windows",
    expected_sha256: null,
  },
];

let mockApps: InstalledAndroidApp[] = [
  {
    package_name: "com.miHoYo.GenshinImpact",
    app_name: "Genshin Impact",
    version: "5.2.0",
  },
  {
    package_name: "com.activision.callofduty.shooter",
    app_name: "Call of Duty: Mobile",
    version: "1.0.48",
  },
  {
    package_name: "com.riotgames.league.wildrift",
    app_name: "League of Legends: Wild Rift",
    version: "5.3.0",
  },
  {
    package_name: "com.android.vending",
    app_name: "Google Play Store",
    version: "43.8.21",
  },
];

function computeReport(items: DependencyStatusItem[]): PreflightReport {
  return {
    all_mandatory_ready: items
      .filter((i) => i.mandatory)
      .every((i) => i.status === "ready"),
    items: items.map((i) => ({ ...i })),
  };
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function cloneSnapshot(): HostDashboardSnapshot {
  return {
    ...mockSnapshot,
    profile: { ...mockSnapshot.profile },
    paired_devices: mockSnapshot.paired_devices.map((d) => ({ ...d })),
  };
}

export async function getDashboardSnapshot(): Promise<HostDashboardSnapshot> {
  if (isTauriRuntime()) {
    return invoke<HostDashboardSnapshot>("get_dashboard_snapshot");
  }
  await delay(80);
  return cloneSnapshot();
}

export async function runPreflightCheck(): Promise<PreflightReport> {
  if (isTauriRuntime()) {
    return invoke<PreflightReport>("run_preflight_check");
  }
  await delay(220);
  return computeReport(mockDependencies);
}

export async function provisionDependency(
  id: DependencyId
): Promise<DependencyStatusItem> {
  if (isTauriRuntime()) {
    return invoke<DependencyStatusItem>("provision_dependency", { id });
  }
  await delay(650);
  const idx = mockDependencies.findIndex((d) => d.id === id);
  if (idx === -1) {
    throw new Error(`Dependência desconhecida: ${id}`);
  }
  const updated: DependencyStatusItem = {
    ...mockDependencies[idx],
    status: "ready",
    detected_version:
      mockDependencies[idx].detected_version ?? "Configurado automaticamente",
    detail_message: `${mockDependencies[idx].display_name} verificado/configurado pelo provisionador.`,
  };
  mockDependencies = mockDependencies.map((item, i) =>
    i === idx ? updated : item
  );
  return { ...updated };
}

export async function startAndroidVm(): Promise<HostDashboardSnapshot> {
  if (isTauriRuntime()) {
    return invoke<HostDashboardSnapshot>("start_android_vm");
  }
  await delay(320);
  mockSnapshot = { ...mockSnapshot, vm_state: "running_virtual_display" };
  return cloneSnapshot();
}

export async function stopAndroidVm(): Promise<HostDashboardSnapshot> {
  if (isTauriRuntime()) {
    return invoke<HostDashboardSnapshot>("stop_android_vm");
  }
  await delay(240);
  mockSnapshot = { ...mockSnapshot, vm_state: "stopped", active_client: null };
  return cloneSnapshot();
}

export async function restartAndroidVm(): Promise<HostDashboardSnapshot> {
  if (isTauriRuntime()) {
    return invoke<HostDashboardSnapshot>("restart_android_vm");
  }
  await delay(420);
  mockSnapshot = { ...mockSnapshot, vm_state: "running_virtual_display" };
  return cloneSnapshot();
}

export async function updateVmSettings(
  settings: UpdateVmSettingsInput
): Promise<HostDashboardSnapshot> {
  if (isTauriRuntime()) {
    return invoke<HostDashboardSnapshot>("update_vm_settings", { settings });
  }
  await delay(180);
  mockSnapshot = {
    ...mockSnapshot,
    profile: { ...settings.profile },
    auto_stop_after_disconnect_mins: settings.auto_stop_after_disconnect_mins,
    mute_host_audio_on_stream: settings.mute_host_audio_on_stream,
  };
  return cloneSnapshot();
}

export async function generatePairingPin(
  lanIp: string,
  tailscaleIp: string | null
): Promise<PairingChallenge> {
  if (isTauriRuntime()) {
    return invoke<PairingChallenge>("generate_pairing_pin", {
      lan_ip: lanIp,
      tailscale_ip: tailscaleIp,
    });
  }
  await delay(160);
  const trimmedLan = lanIp.trim();
  if (!trimmedLan) {
    throw new Error("Informe um endereço IP LAN válido para gerar o pareamento.");
  }
  const normalizedTs = tailscaleIp && tailscaleIp.trim().length > 0
    ? tailscaleIp.trim()
    : null;
  const pin = String(Math.floor(100000 + Math.random() * 900000));
  const payload = {
    app: "LunaMobile",
    version: 1,
    lan_ip: trimmedLan,
    tailscale_ip: normalizedTs,
    port: mockSnapshot.control_port,
    pin,
  };
  return {
    pin_code: pin,
    qr_payload_json: JSON.stringify(payload),
    expires_in_secs: 120,
  };
}

export async function getNetworkAddresses(): Promise<NetworkAddresses> {
  if (isTauriRuntime()) {
    return invoke<NetworkAddresses>("get_network_addresses");
  }
  await delay(100);
  return {
    lan_ip: "192.168.1.42",
    tailscale_ip: "100.88.12.5",
    all_ipv4: ["192.168.1.42", "100.88.12.5"],
  };
}

export async function listInstalledApps(): Promise<InstalledAndroidApp[]> {
  if (isTauriRuntime()) {
    return invoke<InstalledAndroidApp[]>("list_android_apps");
  }
  await delay(140);
  return mockApps.map((a) => ({ ...a }));
}

export async function installApkPackage(
  apkPath: string
): Promise<InstalledAndroidApp> {
  if (isTauriRuntime()) {
    return invoke<InstalledAndroidApp>("install_android_apk", {
      apk_path: apkPath,
    });
  }
  await delay(420);
  const trimmed = apkPath.trim();
  if (!trimmed || !/\.apk$/i.test(trimmed)) {
    throw new Error("O arquivo selecionado deve ter extensão .apk.");
  }
  const baseName = trimmed.split(/[/\\]/).pop() ?? trimmed;
  const cleanName = baseName.replace(/\.apk$/i, "").replace(/[_-]+/g, " ").trim() || "App Instalado";
  const slug = cleanName
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, ".")
    .replace(/^\.+|\.+$/g, "");
  const installed: InstalledAndroidApp = {
    package_name: `com.local.${slug || "sideload"}`,
    app_name: cleanName,
    version: "1.0.0",
  };
  mockApps = [
    installed,
    ...mockApps.filter((item) => item.package_name !== installed.package_name),
  ];
  return installed;
}
